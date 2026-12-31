//! 汇报包渲染测试：六节齐备 / 空项目诚实缺席 / 确认过的规格不进替决
//! 清单 / 复核清单聚合 / 全臂人控字段消毒（BUG-20261210-010）。

use super::*;
use crate::assignment::Actor;
use crate::models::{IssueStatus, NewIssue, NewTouchpoint};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// 唯一临时目录（crate 无 tempfile 依赖，与 store/tests.rs 同款）。
fn temp_root(name: &str) -> PathBuf {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-wrtest-{}-{name}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn temp_store(name: &str) -> BoardStore {
    let dir = temp_root(name);
    BoardStore::open(&dir.join("board.db"), "NB").expect("open store")
}

fn admin() -> Actor {
    Actor::admin("tester")
}

fn make_project(store: &BoardStore, name: &str) -> crate::models::Project {
    store
        .create_project(
            name,
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
}

fn make_issue(store: &BoardStore, title: &str, project_id: i64) -> Issue {
    store
        .create_issue(NewIssue {
            title: title.to_string(),
            description: "说明".to_string(),
            project_id: Some(project_id),
            creator: admin(),
            ..Default::default()
        })
        .unwrap()
}

fn mark_done(store: &BoardStore, id: i64) {
    let actor = Actor::system("test");
    store
        .transition_issue(id, IssueStatus::Todo, &actor)
        .unwrap();
    store
        .transition_issue(id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(id, IssueStatus::InReview, &actor)
        .unwrap();
    store
        .transition_issue(id, IssueStatus::Done, &actor)
        .unwrap();
}

fn system_comment(store: &BoardStore, issue_id: i64, content: &str) {
    store
        .add_comment(crate::models::NewComment {
            issue_id,
            author: Actor::system("test"),
            content: content.to_string(),
            parent_id: None,
            ctype: crate::models::CommentType::System,
        })
        .unwrap();
}

fn hang_tp(
    store: &BoardStore,
    issue_id: i64,
    project_id: i64,
    kind: crate::models::TouchpointKind,
    payload: &str,
) -> crate::models::Touchpoint {
    store
        .create_touchpoint(&NewTouchpoint {
            issue_id,
            project_id: Some(project_id),
            kind,
            deadline_ms: 0,
            payload: payload.to_string(),
        })
        .unwrap()
}

#[test]
fn empty_project_renders_honest_absences() {
    let store = temp_store("empty");
    let project = make_project(&store, "空项目");
    let report = render_project_report(&store, project.id, &[]).unwrap();
    assert!(report.contains("# 项目汇报包：空项目"));
    assert!(report.contains("## 一、做了什么"));
    assert!(report.contains("项目下无单据"));
    assert!(report.contains("## 二、未确认规格假设清单"));
    assert!(report.contains("无——本项目的规格都经人工确认"));
    assert!(report.contains("## 三、红队迷路报告"));
    assert!(report.contains("无——本项目无原型触点"));
    assert!(report.contains("## 四、行为闸结果"));
    assert!(report.contains("## 五、预算消耗"));
    assert!(report.contains("无已记账任务"));
    assert!(report.contains("## 六、人工复核清单"));
    assert!(report.contains("永不阻塞"));
}

#[test]
fn full_project_renders_all_six_sections() {
    let store = temp_store("full");
    let project = make_project(&store, "全量项目");
    let a = make_issue(&store, "任务甲", project.id);
    let b = make_issue(&store, "任务乙", project.id);
    mark_done(&store, a.id);
    mark_done(&store, b.id);
    system_comment(&store, a.id, "✅ 验收通过（无人值守自动收货）");

    // 派发完成记录（预算/归因面）。
    store
        .insert_dispatch("task-a", a.id, "node-a", &Actor::system("test"))
        .unwrap();
    store
        .finish_dispatch("task-a", crate::models::dispatch_state::DONE)
        .unwrap();

    // 甲：超时默认的规格触点（替决假设清单素材）+ 通过的原型触点（迷路/闸素材）。
    let spec = hang_tp(
        &store,
        a.id,
        project.id,
        crate::models::TouchpointKind::Spec,
        r#"{"version":"v1","spec":"草案","assumptions":["假设一：单机即可","假设二：无登录"],"distilled":true}"#,
    );
    store
        .transition_touchpoint(
            spec.id,
            crate::models::TouchpointStatus::TimeoutDefaulted,
            r#"{"default_action":"proceed_with_draft","origin":"unattended"}"#,
        )
        .unwrap();
    hang_tp(
        &store,
        a.id,
        project.id,
        crate::models::TouchpointKind::Prototype,
        r#"{"version":1,"machine_gate":"pass","summary":"全部试玩场景通过","report":"{}"}"#,
    );

    // 乙：否决过的原型触点（迷路报告否决计数素材）。
    let proto = hang_tp(
        &store,
        b.id,
        project.id,
        crate::models::TouchpointKind::Prototype,
        r#"{"version":1,"machine_gate":"fail","summary":"碰撞体缺失"}"#,
    );
    store
        .transition_touchpoint(
            proto.id,
            crate::models::TouchpointStatus::VetoedLocal,
            "本地试玩否决",
        )
        .unwrap();

    let usage = vec![("task-a".to_string(), "node-a".to_string(), 100, 50, None)];
    let report = render_project_report(&store, project.id, &usage).unwrap();

    // ① 表格 + 系统备注。
    assert!(report.contains("## 一、做了什么"));
    assert!(report.contains("任务甲") && report.contains("任务乙"));
    assert!(report.contains("无人值守自动收货"));
    // ② 替决假设清单。
    assert!(report.contains("假设一：单机即可"));
    assert!(report.contains("假设二：无登录"));
    // ③ 迷路报告。
    assert!(report.contains("## 三、红队迷路报告"));
    assert!(report.contains("全部试玩场景通过"));
    assert!(report.contains("否决 1 次"));
    assert!(report.contains("碰撞体缺失"));
    // ④ 行为闸。
    assert!(report.contains("规格蒸馏 ✅"));
    assert!(report.contains("原型机器闸 pass"));
    // ⑤ 预算。
    assert!(report.contains("input 100 + output 50 = 150 tokens"));
    // ⑥ 复核清单：超时直通 + 否决待续 + 关门不锁门线。
    assert!(report.contains("超时按默认流转"));
    assert!(report.contains("origin=unattended"));
    assert!(report.contains("否决待续"));
    assert!(report.contains("以上是标记面，不是闸门"));
}

#[test]
fn confirmed_spec_never_enters_assumptions() {
    let store = temp_store("confirmed");
    let project = make_project(&store, "确认项目");
    let issue = make_issue(&store, "人工确认单", project.id);
    mark_done(&store, issue.id);
    let spec = hang_tp(
        &store,
        issue.id,
        project.id,
        crate::models::TouchpointKind::Spec,
        r#"{"version":"v1","assumptions":["不该出现的假设"]}"#,
    );
    store
        .transition_touchpoint(
            spec.id,
            crate::models::TouchpointStatus::Confirmed,
            "用户确认",
        )
        .unwrap();
    let report = render_project_report(&store, project.id, &[]).unwrap();
    assert!(report.contains("无——本项目的规格都经人工确认"));
    assert!(
        !report.contains("不该出现的假设"),
        "确认过的假设不得进替决清单"
    );
}

#[test]
fn review_section_lists_parked_and_escalations() {
    let store = temp_store("review");
    let project = make_project(&store, "复核项目");
    let issue = make_issue(&store, "停车单", project.id);
    mark_done(&store, issue.id);
    let spec = hang_tp(
        &store,
        issue.id,
        project.id,
        crate::models::TouchpointKind::Spec,
        r#"{"version":"v1"}"#,
    );
    store
        .transition_touchpoint(
            spec.id,
            crate::models::TouchpointStatus::ParkedSync,
            "否决熔断停车",
        )
        .unwrap();
    // escalate_human 决策留痕（activity_log）。
    store
        .add_activity(
            issue.id,
            &Actor::system("review"),
            "auto_decide",
            Some(r#"{"decision":"escalate_human"}"#),
        )
        .unwrap();

    let report = render_project_report(&store, project.id, &[]).unwrap();
    assert!(report.contains("已停车标「需同步沟通」"));
    assert!(report.contains("escalate_human"));
}

/// 编号数值序回归（BUG-20261116-042）：汇报包 done 表按数值序列出
/// （字典序直排会把 NB-10 排在 NB-2 前）。
#[test]
fn report_lists_issues_in_numeric_order() {
    let store = temp_store("numorder");
    let project = make_project(&store, "数值序");
    for k in 1..=12 {
        let iss = make_issue(&store, &format!("任务{k}"), project.id);
        mark_done(&store, iss.id);
    }
    let report = render_project_report(&store, project.id, &[]).unwrap();
    let p9 = report.find("NB-9").expect("NB-9 in report");
    let p10 = report.find("NB-10").expect("NB-10 in report");
    assert!(p9 < p10, "报告编号顺序应为数值序（NB-9 在 NB-10 前）");
}

#[test]
fn table_cell_survives_newline_and_carriage_return_title() {
    // BUG-20261209-036：标题可含换行（create_issue 只查 trim 非空），表格
    // 单元格必须把 `\n`/`\r` 折叠为空格（`\r` 与 `\n` 同为 CommonMark 行
    // 结尾）——否则汇报包「做了什么」表被拆行破表。
    let store = temp_store("cellnl");
    let project = make_project(&store, "换行标题");
    let a = make_issue(&store, "第一行\n第二行", project.id);
    let b = make_issue(&store, "回车行\r尾", project.id);
    mark_done(&store, a.id);
    mark_done(&store, b.id);
    let report = render_project_report(&store, project.id, &[]).unwrap();
    let rows = report.lines().filter(|l| l.starts_with("| NB-")).count();
    assert_eq!(rows, 2, "标题换行/回车不得拆行：{report}");
    assert!(report.contains("第一行 第二行"));
    assert!(report.contains("回车行 尾"));
}

/// BUG-20261210-010：汇报包渲染除 done 表（036 已钉）外全部六节此前零
/// 消毒——project.name / issue.title / assumptions / summary / origin
/// 等人控字段直插 markdown：换行拆行破节、`|` 破表、与固定文案撞形。
/// 上游可达性：create_project 只查 trim 非空（store.rs），触点 payload /
/// human_input 为自由 JSON。回归锁：所有臂经 cell()（md_table_cell）——
/// `|` 转义 `\|`、`\n`/`\r` 折空格，报告行结构不被拆坏。
#[test]
fn wrapup_sanitizes_all_user_controlled_interpolations() {
    let store = temp_store("sanitize");
    // H1 项目名 + 单据标题 + 系统备注：竖线 + 换行。
    let project = make_project(&store, "恶|意\n项目名");
    let issue = make_issue(&store, "标|题\n第二行", project.id);
    mark_done(&store, issue.id);
    system_comment(&store, issue.id, "备注|A\n备注B");

    // 规格触点超时直通：assumptions 载荷 + human_input.origin（复核清单
    // 素材）均带竖线 + 换行。
    let spec = hang_tp(
        &store,
        issue.id,
        project.id,
        crate::models::TouchpointKind::Spec,
        r#"{"version":"v1","spec":"草案","assumptions":["假|设\n第二条"],"distilled":true}"#,
    );
    store
        .transition_touchpoint(
            spec.id,
            crate::models::TouchpointStatus::TimeoutDefaulted,
            r#"{"default_action":"proceed_with_draft","origin":"unattended|x\ny"}"#,
        )
        .unwrap();

    // 原型触点：summary 载荷带竖线 + 换行（迷路报告素材）。
    hang_tp(
        &store,
        issue.id,
        project.id,
        crate::models::TouchpointKind::Prototype,
        r#"{"version":1,"machine_gate":"pass","summary":"摘要|A\n摘要B","report":"{}"}"#,
    );

    let report = render_project_report(&store, project.id, &[]).unwrap();

    // H1 单行且已消毒（`|` 转义 + 换行折叠）。
    let h1 = report.lines().next().unwrap();
    assert_eq!(h1, "# 项目汇报包：恶\\|意 项目名", "H1 项目名须消毒：{h1}");

    // done 表行恰好 1 行（标题换行不拆表）；备注列消毒。
    let table_rows = report.lines().filter(|l| l.starts_with("| NB-")).count();
    assert_eq!(table_rows, 1, "done 表行不得被标题/备注换行拆开：{report}");
    assert!(
        report.contains("备注\\|A 备注B"),
        "系统备注须消毒：{report}"
    );

    // 假设清单/迷路报告的标题行恰好各 1 行；条目与摘要消毒。
    let titled = report.lines().filter(|l| l.starts_with("**NB-")).count();
    assert_eq!(titled, 2, "替决/迷路标题行不得被标题换行拆开：{report}");
    assert!(
        report.contains("假\\|设 第二条"),
        "假设条目须消毒：{report}"
    );
    assert!(
        report.contains("摘要\\|A 摘要B"),
        "评审摘要须消毒：{report}"
    );

    // 行为闸 + 复核清单条目恰好各 1 行（闸行含消毒标题；复核行含消毒
    // origin）。
    let bullets = report.lines().filter(|l| l.starts_with("- NB-")).count();
    assert_eq!(
        bullets, 2,
        "闸/复核条目不得被标题或 origin 换行拆开：{report}"
    );
    assert!(
        report.contains("origin=unattended\\|x y"),
        "复核 origin 须消毒：{report}"
    );
}

/// BUG-20261230-025 回归锁：行为闸节 parts 汇合点消毒。规格触点 payload
/// 的 version 是蒸馏 LLM 产物 as_str 直取（version_of 只 trim 首尾，内部
/// 换行/竖线存活）；010 横扫只钉了标题/assumptions/summary/origin（其
/// spec 夹具 version 为干净 "v1"），本臂漏网——换行 version 把闸条目
/// 拆成两行。
#[test]
fn gate_section_spec_version_payload_sanitized() {
    let store = temp_store("gatever");
    let project = make_project(&store, "版本消毒");
    let issue = make_issue(&store, "普通单", project.id);
    hang_tp(
        &store,
        issue.id,
        project.id,
        crate::models::TouchpointKind::Spec,
        r#"{"version":"v2\r\n恶|意行","spec":"草案","distilled":true}"#,
    );

    let report = render_project_report(&store, project.id, &[]).unwrap();
    let gate: Vec<&str> = report
        .lines()
        .filter(|l| l.starts_with("- NB-") && l.contains("规格蒸馏"))
        .collect();
    assert_eq!(gate.len(), 1, "行为闸条目不得被 version 换行拆开：{report}");
    assert!(
        gate[0].contains(r"规格蒸馏 ✅（v2  恶\|意行）"),
        "version 须折叠换行并转义 |：{:?}",
        gate[0]
    );
    assert!(
        !report
            .lines()
            .any(|l| l.contains("意行）") && !l.starts_with("- NB-")),
        "version 换行后的尾巴不得成为独立行：{report}"
    );
}

#[cfg(feature = "requirement-dev")]
#[test]
fn wrapup_includes_eight_step_record_section_for_requirement_dev() {
    use crate::models::{NewIssue, ProjectPhase, TaskOrigin};
    use crate::project_steps::{StepAction, format_step_line};

    let store = temp_store("reqdev-steps-section");
    let p_dev = make_project(&store, "普通项目开发");
    let rep_dev = render_project_report(&store, p_dev.id, &[]).unwrap();
    assert!(
        !rep_dev.contains("## 七、八步执行记录"),
        "project-dev 不应出现需求开发八步节"
    );

    let p_req = store
        .create_project(
            "需求开发交付",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    let umbrella = store
        .create_issue(NewIssue {
            title: "项目伞单".into(),
            description: String::new(),
            priority: 1,
            creator: crate::Actor::system("board"),
            project_id: Some(p_req.id),
            origin: Some(TaskOrigin {
                origin_type: "project".into(),
                origin_id: p_req.id.to_string(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    for step in 1..=8u8 {
        system_comment(
            &store,
            umbrella.id,
            &format_step_line(step, StepAction::Complete, &format!("完成第{step}步")),
        );
    }
    store
        .set_project_phase(p_req.id, ProjectPhase::Completed)
        .unwrap();

    let rep_req = render_project_report(&store, p_req.id, &[]).unwrap();
    assert!(
        rep_req.contains("## 七、八步执行记录"),
        "requirement-dev 汇报包必须包含八步执行记录节：{rep_req}"
    );
    for (no, name) in [
        (1, "需求识别"),
        (2, "方案设计+方案确认"),
        (3, "验收设计"),
        (4, "规格冻结"),
        (5, "迭代实现"),
        (6, "验证构建"),
        (7, "集成验证"),
        (8, "验收交付+报告回写"),
    ] {
        assert!(
            rep_req.contains(&format!("| 步骤 {no}/8 | {name} |")),
            "汇报包缺步骤 {no}/8（{name}）：{rep_req}"
        );
    }
}
