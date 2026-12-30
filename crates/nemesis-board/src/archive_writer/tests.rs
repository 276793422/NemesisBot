//! archive_writer 里程碑写入测试（看板项目档案 goal）。

use super::*;
use crate::models::NewIssue;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// 唯一临时目录（crate 无 tempfile 依赖，与 store/tests.rs 同款）。
fn temp_root(name: &str) -> PathBuf {
    static SEQ: AtomicU32 = AtomicU32::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-awtest-{}-{name}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn temp_store(name: &str) -> BoardStore {
    let dir = temp_root(name);
    BoardStore::open(&dir.join("board.db"), "NB").expect("open store")
}

/// 建一个绑定了档案目录（含脚手架）的项目 + 一个项目内 issue。
fn fixture(store: &BoardStore, name: &str) -> (i64, Issue, PathBuf) {
    let root = temp_root(name);
    crate::archive::ensure_scaffold(&root, 0, name, "active").expect("scaffold");
    let project = store
        .create_project(
            name,
            "",
            None,
            "",
            "",
            Some(root.to_str().unwrap()),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let issue = store
        .create_issue(NewIssue {
            title: format!("任务{name}"),
            description: "说明".to_string(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    (project.id, issue, root)
}

#[test]
fn plan_milestone_writes_docs_plan_md_with_dependencies() {
    let store = temp_store("plan");
    let (_pid, issue, root) = fixture(&store, "planproj");
    let subs = vec![
        PlannedSubIssue {
            required_profession: String::new(),
            required_backend: String::new(),
            required_capabilities: vec![],
            title: "子任务零".into(),
            description: "第一步".into(),
            required_role: String::new(),
            required_tags: vec!["rust".into()],
            acceptance_criteria: "[CHECK] file:out/a.md exists".into(),
            depends_on: vec![],
            milestone: true,
        },
        PlannedSubIssue {
            required_profession: String::new(),
            required_backend: String::new(),
            required_capabilities: vec![],
            title: "子任务一".into(),
            description: String::new(),
            required_role: "coder".into(),
            required_tags: vec![],
            acceptance_criteria: String::new(),
            depends_on: vec![0],
            milestone: false,
        },
    ];
    write_plan_milestone(&store, &issue, &subs);
    let md = std::fs::read_to_string(root.join("docs").join("plan.md")).unwrap();
    assert!(md.contains("# 拆解计划"));
    assert!(md.contains("子任务零") && md.contains("子任务一"));
    assert!(md.contains("依赖：子0"), "依赖边渲染：{md}");
    assert!(md.contains("rust"), "标签渲染");
    assert!(md.contains("coder"), "角色渲染");
    assert!(md.contains("[CHECK] file:out/a.md exists"), "锚点行透传");
    // timeline 有 plan 事件。
    let tl = std::fs::read_to_string(root.join("timeline.jsonl")).unwrap();
    assert!(tl.contains("\"kind\":\"plan\""), "timeline plan 事件: {tl}");
}

/// BUG-20261210-010：plan.md 单行插值（父单 bullet / 子单 heading）此前
/// 零消毒——人控标题可含换行（create_issue 只查 trim 非空）/竖线，拆坏
/// 行结构。回归锁：md_table_cell 折行 + 转义，bullet 与 heading 各单行。
#[test]
fn plan_milestone_sanitizes_titles() {
    let store = temp_store("plansani");
    let (pid, _issue, root) = fixture(&store, "saniproj");
    let parent = store
        .create_issue(NewIssue {
            title: "父|题\n父二行".to_string(),
            description: "说明".to_string(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    let subs = vec![PlannedSubIssue {
        required_profession: String::new(),
        required_backend: String::new(),
        required_capabilities: vec![],
        title: "子|题\n子二行".into(),
        description: "正文".into(),
        required_role: String::new(),
        required_tags: vec![],
        acceptance_criteria: String::new(),
        depends_on: vec![],
        milestone: false,
    }];
    write_plan_milestone(&store, &parent, &subs);
    let md = std::fs::read_to_string(root.join("docs").join("plan.md")).unwrap();
    let bullets = md.lines().filter(|l| l.starts_with("- 父单：")).count();
    assert_eq!(bullets, 1, "父单 bullet 不得被标题换行拆开：{md}");
    assert!(
        md.contains(&format!("- 父单：{} 父\\|题 父二行", parent.number)),
        "父单标题须消毒：{md}"
    );
    let headings = md.lines().filter(|l| l.starts_with("### 子0：")).count();
    assert_eq!(headings, 1, "子单 heading 不得被标题换行拆开：{md}");
    assert!(
        md.contains("### 子0：子\\|题 子二行"),
        "子单标题须消毒：{md}"
    );
}

/// BUG-20261230-025：010 横扫把里程碑元信息行判「净」的前提（节点名属集群
/// 身份校验面）不成立（008 已证 worker 名无字符集校验）——派发 / 交付 /
/// 评审三份记录的元信息行此前零消毒，换行拆行。只折行不转义（非表格行）。
#[test]
fn milestone_meta_lines_fold_newlines() {
    let store = temp_store("metasani");
    let (_pid, issue, root) = fixture(&store, "metasaniproj");
    let rec = root.join("records").join(&issue.number);

    write_dispatch_milestone(&store, &issue, "Node\r\nB|injector", "task\n-1", None);
    let disp = std::fs::read_to_string(rec.join("dispatch.md")).unwrap();
    assert_eq!(
        disp.lines()
            .filter(|l| l.starts_with("- 目标 worker："))
            .count(),
        1,
        "{disp}"
    );
    assert!(disp.contains("- 目标 worker：Node  B|injector\n"), "{disp}");
    assert!(disp.contains("- task_id：`task -1`\n"), "{disp}");

    write_delivery_milestone(&store, &issue, "Node\nB", true, "摘要正文\n第二行保留");
    let del = std::fs::read_to_string(rec.join("delivery.md")).unwrap();
    assert!(del.contains("- worker：Node B\n"), "{del}");
    assert_eq!(
        del.lines().filter(|l| l.starts_with("- worker：")).count(),
        1,
        "{del}"
    );
    // 摘要是段落正文：原样保留（不在记录行消毒范围）。
    assert!(del.ends_with("摘要正文\n第二行保留\n"), "{del}");

    write_review_milestone(
        &store,
        &issue,
        "Node\r\nB",
        "auto_accept",
        "PASS",
        &serde_json::json!({ "decision": "auto_accept" }),
    );
    let rev = std::fs::read_to_string(
        root.join("docs")
            .join("review")
            .join(format!("{}.md", issue.number)),
    )
    .unwrap();
    assert!(rev.contains("- 决策者节点：Node  B\n"), "{rev}");
    assert_eq!(
        rev.lines()
            .filter(|l| l.starts_with("- 决策者节点："))
            .count(),
        1,
        "{rev}"
    );
}

/// BUG-20261230-025：plan.md 子单记录行折行。可达位点两处——role 无格式
/// 校验（parse_plan 只校验 backend/profession/capabilities）、验收首行
/// `.lines()` 不剥行内孤立 `\r`（CommonMark 行结尾）。能力词行上游已校验
/// （planner::capabilities_format_error：严格臂拒、宽和臂剔除——锁见
/// planner/tests.rs capabilities_*），汇点折行是纵深防御：本函数 pub，不
/// 假设调用方都走过校验臂。
#[test]
fn plan_milestone_folds_unvalidated_record_lines() {
    let store = temp_store("capsani");
    let (_pid, issue, root) = fixture(&store, "capsaniproj");
    let subs = vec![PlannedSubIssue {
        required_profession: String::new(),
        required_backend: String::new(),
        required_capabilities: vec!["gpu".into(), "dock\ner|x".into()],
        title: "子任务".into(),
        description: String::new(),
        required_role: "dev\n- 伪造派发需求".into(),
        required_tags: vec![],
        acceptance_criteria: "首行\r- 伪造验收行\n第二行不进首行".into(),
        depends_on: vec![],
        milestone: false,
    }];
    write_plan_milestone(&store, &issue, &subs);
    let md = std::fs::read_to_string(root.join("docs").join("plan.md")).unwrap();
    // 可达位点 ①：role 无校验，换行把 bullet 拆成伪造派发需求。
    assert_eq!(
        md.lines().filter(|l| l.starts_with("- 派发需求：")).count(),
        1,
        "{md}"
    );
    assert!(
        md.contains("- 派发需求：role=dev - 伪造派发需求 tags=[]\n"),
        "{md}"
    );
    // 可达位点 ②：行内孤立 `\r` 不被 `lines()` 剥离，仍是行结尾。
    assert_eq!(
        md.lines().filter(|l| l.starts_with("- 验收首行：")).count(),
        1,
        "{md}"
    );
    assert!(md.contains("- 验收首行：首行 - 伪造验收行\n"), "{md}");
    assert!(
        md.lines().all(|l| !l.contains("第二行不进首行")),
        "验收首行只取首行：{md}"
    );
    // 纵深防御：能力词行（上游已拒含空白项）同样单行化。
    assert_eq!(
        md.lines().filter(|l| l.starts_with("- 环境能力：")).count(),
        1,
        "{md}"
    );
    assert!(md.contains("- 环境能力：gpu/dock er|x\n"), "{md}");
    // 换行后的尾巴不得成为独立行（伪造记录）。
    assert!(
        md.lines().all(|l| !l.starts_with("- 伪造")),
        "记录行换行不得拆出伪造 bullet：{md}"
    );
}

#[test]
fn dispatch_and_delivery_and_review_milestones_land_in_records() {
    let store = temp_store("mile");
    let (_pid, issue, root) = fixture(&store, "mileproj");

    write_dispatch_milestone(&store, &issue, "node-b", "task-42", None);
    let rec = root.join("records").join(&issue.number);
    let disp = std::fs::read_to_string(rec.join("dispatch.md")).unwrap();
    assert!(disp.contains("node-b"));
    assert!(disp.contains("task-42"));
    assert!(disp.contains("P4 起填充"), "P2 阶段基线标记留空占位");
    assert!(disp.contains(issue.acceptance_criteria.as_deref().unwrap_or("")));

    write_delivery_milestone(&store, &issue, "node-b", true, "完成交付");
    let del = std::fs::read_to_string(rec.join("delivery.md")).unwrap();
    assert!(del.contains("✅ 成功") && del.contains("完成交付"));

    // 失败交付同样入档（零信息丢失）。
    write_delivery_milestone(&store, &issue, "node-b", false, "锚点未过");
    let del = std::fs::read_to_string(rec.join("delivery.md")).unwrap();
    assert!(del.contains("⛔ 失败") && del.contains("锚点未过"));

    write_review_milestone(
        &store,
        &issue,
        "node-a",
        "auto_accept",
        "PASS",
        &serde_json::json!({ "decision": "auto_accept", "verdict": "PASS" }),
    );
    let rev = std::fs::read_to_string(
        root.join("docs")
            .join("review")
            .join(format!("{}.md", issue.number)),
    )
    .unwrap();
    assert!(rev.contains("auto_accept") && rev.contains("PASS"));
    assert!(rev.contains("\"decision\""), "details JSON 原样投影");

    let tl = std::fs::read_to_string(root.join("timeline.jsonl")).unwrap();
    for kind in ["\"dispatch\"", "\"delivery\"", "\"review\""] {
        assert!(tl.contains(kind), "timeline 缺 {kind}: {tl}");
    }
}

#[test]
fn milestones_silently_skip_legacy_projects_without_directory() {
    let store = temp_store("legacy");
    let project = store
        .create_project(
            "存量",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let issue = store
        .create_issue(NewIssue {
            title: "旧任务".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    // 存量项目（无 directory）：四个里程碑全跳过，不炸不写。
    write_plan_milestone(&store, &issue, &[]);
    write_dispatch_milestone(&store, &issue, "node-b", "t", None);
    write_delivery_milestone(&store, &issue, "node-b", true, "x");
    write_review_milestone(
        &store,
        &issue,
        "n",
        "auto_accept",
        "PASS",
        &serde_json::json!({}),
    );
}

#[test]
fn write_failure_is_visible_not_blocking() {
    let store = temp_store("fail");
    let (_pid, issue, root) = fixture(&store, "failproj");
    // 破坏脚手架：docs 替换成同名文件 → 写 plan.md 必败。
    std::fs::remove_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("docs"), b"not a dir").unwrap();
    write_plan_milestone(&store, &issue, &[]); // 必须不 panic、不阻塞
    // 诚实可见：审计留痕 archive_write_failed。
    let acts = store
        .list_recent_activity(50, Some(ACTIVITY_ARCHIVE_WRITE_FAILED))
        .unwrap();
    assert!(
        acts.iter().any(|a| a.activity.issue_id == issue.id),
        "写失败必须留审计"
    );
    // timeline 同样缺脚手架保护：不 panic。
    std::fs::remove_file(root.join("timeline.jsonl")).unwrap();
    timeline(&store, &root, &issue, "x", "y");
}

#[test]
fn sync_manifest_projects_status_into_project_json() {
    let store = temp_store("sync");
    let (pid, _issue, root) = fixture(&store, "syncproj");
    store
        .update_project(
            pid,
            &crate::models::ProjectPatch {
                status: Some("in_progress".into()),
                ..Default::default()
            },
        )
        .unwrap();
    sync_project_manifest(&store, pid);
    let m = crate::archive::read_manifest(&root).unwrap();
    assert_eq!(m.status, "in_progress");
    assert_eq!(m.name, "syncproj");
    assert_eq!(
        m.project_id, pid,
        "sync 必须回填真实 project_id（脚手架先建时 id=0）"
    );
    // 存量项目 / 不存在的项目：静默跳过。
    sync_project_manifest(&store, 999_999);
}

/// requirement-dev 技术方案保护：方案起草链写入的 plan.md（含 `## 打包脚本`
/// 章节）在拆解里程碑写入时必须保全——技术方案在前、拆解计划追加在后；
/// 重复执行幂等（旧拆解段剥离后重追加，技术方案恒一份）。
#[test]
fn plan_milestone_preserves_technical_plan_with_package_script() {
    let store = temp_store("planreq");
    let (_pid, issue, root) = fixture(&store, "reqproj");
    let technical =
        "# 技术方案设计\n\n## 方案摘要\n\n单模块方案。\n\n## 打包脚本\n\n```sh\necho hi\n```\n";
    let plan_path = root.join("docs").join("plan.md");
    std::fs::write(&plan_path, technical).unwrap();
    let subs = vec![PlannedSubIssue {
        required_profession: String::new(),
        required_backend: String::new(),
        required_capabilities: vec![],
        title: "子任务零".into(),
        description: String::new(),
        required_role: String::new(),
        required_tags: vec![],
        acceptance_criteria: String::new(),
        depends_on: vec![],
        milestone: false,
    }];
    write_plan_milestone(&store, &issue, &subs);
    write_plan_milestone(&store, &issue, &subs); // 幂等：跑两次。
    let md = std::fs::read_to_string(&plan_path).unwrap();
    assert!(md.contains("## 打包脚本"), "打包脚本章节必须保全：{md}");
    assert!(
        md.contains("echo hi") && md.starts_with("# 技术方案设计"),
        "技术方案在前：{md}"
    );
    assert_eq!(
        md.matches("# 拆解计划").count(),
        1,
        "拆解计划恒一份（幂等）：{md}"
    );
    assert_eq!(md.matches("# 技术方案设计").count(), 1);
    assert!(md.contains("### 子0：子任务零"), "拆解段内容在：{md}");
}

/// project-dev 重拆语义不变：既有 plan.md 是旧拆解计划（无打包脚本章节）
/// 时维持覆盖——新拆解计划整体替换，旧内容不残留。
#[test]
fn plan_milestone_overwrites_plain_breakdown() {
    let store = temp_store("planovr");
    let (_pid, issue, root) = fixture(&store, "ovrproj");
    let plan_path = root.join("docs").join("plan.md");
    std::fs::write(&plan_path, "# 拆解计划\n\n- 父单：NB-X 旧内容\n").unwrap();
    let subs = vec![PlannedSubIssue {
        required_profession: String::new(),
        required_backend: String::new(),
        required_capabilities: vec![],
        title: "新子任务".into(),
        description: String::new(),
        required_role: String::new(),
        required_tags: vec![],
        acceptance_criteria: String::new(),
        depends_on: vec![],
        milestone: false,
    }];
    write_plan_milestone(&store, &issue, &subs);
    let md = std::fs::read_to_string(&plan_path).unwrap();
    assert!(!md.contains("旧内容"), "旧拆解计划须被覆盖：{md}");
    assert!(md.contains("### 子0：新子任务"));
    assert_eq!(md.matches("# 拆解计划").count(), 1);
}
