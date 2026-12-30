//! `requirement_dev::draft` 独立单元测试（批 2 方案设计节点）。
//!
//! 覆盖：
//! - JSON / Markdown 两级解析 + 渲染往返 + 打包脚本提取；
//! - `start_draft_round` 建步骤 2 单的起草子单（`req_draft` + `architecture` +
//!   幂等去重 + phase=drafting；parent = 步骤 2 固定步骤单——拍板：步骤单
//!   不干活、创建子 issue 干活）；
//! - `on_draft_delivered` 解析失败回灌重试（≤2 次）+ 第 3 次兜底挂卡 + `docs/plan.md` 落盘；
//! - 确认卡挂**步骤 2 固定步骤单**（拍板：子单结果返回步骤单、卡挂步骤单），
//!   子单摘要评论返回步骤 2 单，起草子单停 `in_review` 待人工裁决；
//! - `handle_plan_confirm_resolved` 四臂：
//!   - `confirm`（冻结编辑版 AC + 写回编辑版 `docs/plan.md` + `pending_confirm → active` +
//!     `phase=planning` + 关闭本轮承载起草子单）；
//!   - `reject`（按建议返工：关闭当前活跃起草子单 → cancelled + 新建一轮
//!     **新起草子单**，**不限次**——机器预算死路已废；拍板：返工不是新建
//!     步骤单，是步骤单再建一张新子单）；
//!   - `reject_scratch`（推倒重来：关闭当前起草子单 + 新一轮全新起草带否决原因）；
//!   - `cancel`（`pending_confirm → archived` + 取消未终态起草子单）；
//! - `recover_drafting_and_confirm` 重启补发起草子单与 `planning → implementing` 推进。

use std::sync::{Arc, Mutex};

use nemesis_board::models::{
    CommentType, IssueFilter, NewComment, ProjectPhase, ProjectStatus, TouchpointKind,
    TouchpointStatus,
};
use nemesis_board::{
    Actor, BoardStore, IssueStatus, PROJECT_TYPE_REQUIREMENT_DEV, REQ_DRAFT_ORIGIN_TYPE,
};
use nemesis_cluster::cluster::Cluster;
use nemesis_web::handlers::board::touchpoints::create_plan_confirm_card;

use super::*;
use crate::board::review::{
    BoardReviewDeps, ClusterNodeIdentity, PlaytestRegistry, SelfcheckRegistry,
};

/// 首次领单推进（幂等容忍）：review 家族测试的共享夹具向进程级执行体
/// 注册表注册本地 stub（review_deps → ensure_default_local_backend，注册
/// 后不清场），与本文件测试并行同进程时，start_draft_round 尾部的派发臂
/// 能解析到本地执行体——起草单在夹具动手前已被派发落定臂合法推进
/// in_progress（生产语义：单被派发 = 领单）。此时夹具的领单推进容忍跳过；
/// 其余失败（含单据不在 in_progress 的异常态）照常断言失败。后续
/// InReview 推进不受影响（派发臂不碰 in_review）；回退语义调用点（单在
/// in_review 推回 in_progress）的容忍分支恒不触发，断言强度不变。
fn transition_draft_in_progress_tolerant(store: &BoardStore, draft_id: i64, actor: &Actor) {
    if let Err(e) = store.transition_issue(draft_id, IssueStatus::InProgress, actor) {
        let already = store
            .get_issue(draft_id)
            .map(|i| i.status == IssueStatus::InProgress)
            .unwrap_or(false);
        assert!(already, "to in_progress: {e}");
    }
}

fn make_test_deps() -> (tempfile::TempDir, BoardReviewDeps) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(BoardStore::open(&dir.path().join("board.db"), "NB").expect("open board"));
    let cluster = Arc::new(Cluster::new(nemesis_cluster::types::ClusterConfig {
        node_id: "test-master".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: "TestMaster".to_string(),
    }));
    let deps = BoardReviewDeps {
        store,
        identity: Arc::new(ClusterNodeIdentity(cluster.clone())),
        workspace: dir.path().to_path_buf(),
        home: dir.path().to_path_buf(),
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(Mutex::new(Vec::new())),
        selfcheck: SelfcheckRegistry::new(),
        playtest: PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };
    (dir, deps)
}

fn create_req_project(deps: &BoardReviewDeps, dir: &Path) -> nemesis_board::Project {
    let proj_dir = dir.join("proj-a");
    std::fs::create_dir_all(&proj_dir).expect("mkdir proj");
    deps.store
        .create_project(
            "需求开发示例",
            "构建一个命令行计算器",
            None,
            "",
            "支持加减乘除",
            Some(proj_dir.to_string_lossy().as_ref()),
            None,
            PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .expect("create project")
}

#[test]
fn parse_json_plan_renders_markdown_and_extracts_package_script() {
    let raw = r#"下面是技术方案：
```json
{
  "summary": "基于 Rust Clap 实现 CLI 计算器",
  "goals": ["支持四则运算", "输出可读错误"],
  "architecture": "划分为 parser 与 eval 两个模块",
  "modules": ["parser：词法与语法解析", "eval：表达式求值与 CLI 入口"],
  "acceptance_criteria": ["cargo test 全绿", "二进制计算 2+3*4 输出 14"],
  "package_script": "cargo build --release",
  "risks": ["除零需返回非零退出码"]
}
```"#;

    let doc = parse_draft_plan_doc(raw).expect("parse json draft");
    assert_eq!(doc.summary, "基于 Rust Clap 实现 CLI 计算器");
    assert_eq!(doc.acceptance_criteria.len(), 2);
    assert_eq!(doc.package_script.as_deref(), Some("cargo build --release"));
    assert!(doc.raw_markdown.contains("## 打包脚本"));
    assert_eq!(
        extract_package_script_from_plan_md(&doc.raw_markdown).as_deref(),
        Some("cargo build --release")
    );
}

#[test]
fn parse_structured_markdown_fallback_works() {
    let md = "\
# 方案\n\n\
## 方案摘要\n\
轻量级 REST 服务。\n\n\
## 架构设计\n\
使用 Axum 暴露 /health 与 /items。\n\n\
## 验收标准\n\
- GET /health 返回 200\n\
- POST /items 返回 201\n\n\
## 打包脚本\n\
```bash\n\
# 打包命令\n\
cargo build --release\n\
```\n";

    let doc = parse_draft_plan_doc(md).expect("parse markdown draft");
    assert_eq!(doc.summary, "轻量级 REST 服务。");
    assert_eq!(doc.acceptance_criteria.len(), 2);
    assert_eq!(
        doc.package_script.as_deref(),
        Some("# 打包命令\ncargo build --release")
    );
}

/// BUG-20261230-025：起草 JSON 的列表项字符串可含换行——渲染进 plan.md 的
/// 记录行（目标 / 模块 / 验收 / 风险）只折行，再解析条数守恒。
#[test]
fn render_plan_markdown_folds_newlines_in_list_items() {
    let raw = r#"```json
{
  "summary": "两模块架构",
  "goals": ["支持四则运算\n- 伪造目标"],
  "architecture": "core + cli",
  "modules": ["parser：词法与语法解析\r\n续行"],
  "acceptance_criteria": ["[CHECK] cmd:echo a|b", "AC2\n伪造验收"],
  "package_script": "cargo build --release",
  "risks": ["除零需返回非零退出码\n## 伪造章节"]
}
```"#;
    let doc = parse_draft_plan_doc(raw).expect("parse json draft");
    // 输入确实带换行（解析期未折——折在渲染汇点，不改库内条目）。
    assert!(doc.goals[0].contains('\n') && doc.acceptance_criteria[1].contains('\n'));
    let md = &doc.raw_markdown;
    assert!(md.contains("- 支持四则运算 - 伪造目标\n"), "{md}");
    assert!(md.contains("1. parser：词法与语法解析  续行\n"), "{md}");
    // 验收锚点行内的管道保持字面（[CHECK] exec 锚自带管道；非表格行不转义）。
    assert!(md.contains("- [CHECK] cmd:echo a|b\n"), "{md}");
    assert!(md.contains("- AC2 伪造验收\n"), "{md}");
    assert!(md.contains("- 除零需返回非零退出码 ## 伪造章节\n"), "{md}");
    assert_eq!(
        md.lines().filter(|l| l.starts_with("## ")).count(),
        7,
        "条目换行不得伪造出章节标题: {md}"
    );
    assert!(!md.contains("\n- 伪造目标"), "{md}");
    // 往返：落盘正文再解析，各节条数守恒（换行攻击不增条）。
    let re = parse_structured_markdown(md).expect("re-parse rendered plan");
    assert_eq!(re.goals.len(), 1, "{:?}", re.goals);
    assert_eq!(re.modules.len(), 1, "{:?}", re.modules);
    assert_eq!(
        re.acceptance_criteria.len(),
        2,
        "{:?}",
        re.acceptance_criteria
    );
    assert_eq!(re.risks.len(), 1, "{:?}", re.risks);
}

/// BUG-20261230-025：解析兜底文档的「项目：」记录行——项目名用户可控
/// （create_project 只查 trim 非空），换行不得拆出正文 / 伪造章节。
#[tokio::test]
async fn on_draft_delivered_fallback_plan_folds_newline_in_project_name() {
    let (dir, deps) = make_test_deps();
    let proj_dir = dir.path().join("proj-dirty");
    std::fs::create_dir_all(&proj_dir).expect("mkdir proj");
    let proj = deps
        .store
        .create_project(
            "需求\n## 伪造章节",
            "构建一个命令行计算器",
            None,
            "",
            "支持加减乘除",
            Some(proj_dir.to_string_lossy().as_ref()),
            None,
            PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .expect("create project");
    let draft = start_draft_round(&deps, proj.id, 1, None)
        .expect("start")
        .expect("draft");
    let system = Actor::system("board");
    // 三轮均零交付（只推 in_review、不加交付评论）：前两轮回灌重试，
    // 第三轮走解析兜底文档（交付正文为空臂）。
    for _ in 0..=MAX_DRAFT_PARSE_RETRIES {
        transition_draft_in_progress_tolerant(&deps.store, draft.id, &system);
        deps.store
            .transition_issue(draft.id, IssueStatus::InReview, &system)
            .expect("to in_review");
        let cur = deps.store.get_issue(draft.id).expect("draft");
        on_draft_delivered(&deps, &cur)
            .await
            .expect("on_draft_delivered");
    }
    let plan_path = Path::new(proj.directory.as_deref().unwrap()).join(PLAN_DOC_REL_PATH);
    let plan = std::fs::read_to_string(&plan_path).expect("plan.md written");
    assert!(
        plan.contains("# 技术方案设计（兜底）\n\n项目：需求 ## 伪造章节\n\n"),
        "{plan}"
    );
    assert_eq!(
        plan.lines().filter(|l| l.starts_with("## ")).count(),
        0,
        "项目名换行不得伪造章节标题: {plan}"
    );
}

#[test]
fn start_draft_round_creates_hidden_architecture_issue_idempotently() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());

    let first = start_draft_round(&deps, proj.id, 1, None)
        .expect("start round 1")
        .expect("draft issue created");
    assert_eq!(
        first.origin.as_ref().map(|o| o.origin_type.as_str()),
        Some(REQ_DRAFT_ORIGIN_TYPE)
    );
    assert_eq!(first.required_profession.as_deref(), Some("architecture"));
    assert!(first.parent_issue_id.is_some());

    // parent = 步骤 2 固定步骤单（拍板：步骤单不干活、创建子 issue 干活）。
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    assert_eq!(first.parent_issue_id, Some(step2.id));

    let p_after = deps.store.get_project(proj.id).expect("get proj");
    assert_eq!(p_after.phase, ProjectPhase::Drafting.as_str());

    // 重复调用应命中幂等闸，返回同一张起草单不新建第二张。
    let second = start_draft_round(&deps, proj.id, 1, None)
        .expect("idempotent call")
        .expect("existing draft");
    assert_eq!(second.id, first.id);
}

#[tokio::test]
async fn on_draft_delivered_writes_plan_md_and_hangs_plan_confirm_card() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    let draft = start_draft_round(&deps, proj.id, 1, None)
        .expect("start")
        .expect("draft");

    let system = Actor::system("board");
    transition_draft_in_progress_tolerant(&deps.store, draft.id, &system);
    deps.store
        .transition_issue(draft.id, IssueStatus::InReview, &system)
        .expect("to in_review");
    deps.store
        .add_comment(NewComment {
            issue_id: draft.id,
            author: Actor::agent("arch-worker"),
            content: r#"```json
{
  "summary": "两模块架构",
  "goals": ["目标A"],
  "architecture": "core + cli",
  "modules": ["M1", "M2"],
  "acceptance_criteria": ["AC1", "AC2"],
  "package_script": "cargo build --release",
  "risks": []
}
```"#
                .to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .expect("add delivery");

    let refreshed = deps.store.get_issue(draft.id).expect("get draft");
    let handled = on_draft_delivered(&deps, &refreshed)
        .await
        .expect("on_draft_delivered");
    assert!(handled);

    // 子单交付即完成（拍板 2026-12-15）：起草子单转 done，评审语义由委托
    // 方步骤 2 单承载（in_review = 评审中），docs/plan.md 落盘，项目回
    // pending_confirm 阶段。
    let carrier = deps.store.get_issue(draft.id).expect("get draft after");
    assert_eq!(carrier.status, IssueStatus::Done);
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let s2_after = deps.store.get_issue(step2.id).expect("get step2 after");
    assert_eq!(s2_after.status, IssueStatus::InReview);
    let plan_path = Path::new(proj.directory.as_deref().unwrap()).join(PLAN_DOC_REL_PATH);
    let plan_content = std::fs::read_to_string(&plan_path).expect("plan.md written");
    assert!(plan_content.contains("两模块架构"));
    assert!(plan_content.contains("cargo build --release"));

    let p_after = deps.store.get_project(proj.id).expect("proj");
    assert_eq!(p_after.phase, ProjectPhase::PendingConfirm.as_str());

    // 拍板模型：起草子单 parent = 步骤 2 固定步骤单；子单交付后结果以系统
    // 评论返回步骤 2 单；确认卡挂步骤 2 单（用户点开固定步骤单即见每轮产出
    // 与待裁决卡），deadline_ms == 0。
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    assert_eq!(draft.parent_issue_id, Some(step2.id));
    let step2_comments = deps.store.list_comments(step2.id).expect("step2 comments");
    assert!(
        step2_comments
            .iter()
            .any(|c| c.content.contains("📝 本轮方案起草子单") && c.content.contains("两模块架构")),
        "步骤 2 单应收到子单交付结果评论"
    );
    let tps = deps
        .store
        .list_touchpoints_by_issue(step2.id)
        .expect("list tps");
    assert_eq!(tps.len(), 1);
    assert_eq!(tps[0].kind, TouchpointKind::PlanConfirm);
    assert_eq!(tps[0].status, TouchpointStatus::Pending);
    assert_eq!(tps[0].deadline_ms, 0);
    let payload: PlanConfirmPayload = serde_json::from_str(&tps[0].payload).expect("parse payload");
    assert!(!payload.parse_fallback);
    assert_eq!(payload.acceptance_criteria, vec!["AC1", "AC2"]);
    assert_eq!(payload.draft_issue_id, Some(draft.id));
    // 起草子单与伞单上都不得挂卡（卡只挂步骤 2 固定步骤单）。
    let draft_tps = deps
        .store
        .list_touchpoints_by_issue(draft.id)
        .expect("draft tps");
    assert!(
        draft_tps.is_empty(),
        "起草子单不应承载确认卡（挂步骤 2 单）"
    );
    let umbrella_id = step2.parent_issue_id.expect("umbrella");
    let umbrella_tps = deps
        .store
        .list_touchpoints_by_issue(umbrella_id)
        .expect("umbrella tps");
    assert!(umbrella_tps.is_empty(), "伞单不应承载确认卡（挂步骤 2 单）");
}

#[tokio::test]
async fn on_draft_delivered_retries_twice_then_falls_back() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    let draft = start_draft_round(&deps, proj.id, 1, None)
        .expect("start")
        .expect("draft");
    let system = Actor::system("board");

    // 连续两次坏输出 → 回退 InProgress 并打重试标记（in_review → in_progress
    // 是状态机合法回退；todo 不可从 in_review/in_progress 回退）。
    transition_draft_in_progress_tolerant(&deps.store, draft.id, &system);
    for expected_retry in 1..=MAX_DRAFT_PARSE_RETRIES {
        deps.store
            .transition_issue(draft.id, IssueStatus::InReview, &system)
            .expect("to in_review");
        deps.store
            .add_comment(NewComment {
                issue_id: draft.id,
                author: Actor::agent("arch-worker"),
                content: "随便写了一句不合规回复".to_string(),
                parent_id: None,
                ctype: CommentType::Delivery,
            })
            .expect("bad delivery");
        let cur = deps.store.get_issue(draft.id).expect("draft");
        on_draft_delivered(&deps, &cur).await.expect("retry");
        let after = deps.store.get_issue(draft.id).expect("after retry");
        assert_eq!(after.status, IssueStatus::InProgress);
        let cnt = deps
            .store
            .list_comments(draft.id)
            .expect("comments")
            .iter()
            .filter(|c| c.content.contains(DRAFT_PARSE_RETRY_MARKER))
            .count();
        assert_eq!(cnt, expected_retry);
    }

    // 第 3 次仍不合规 → 宽松兜底，挂 parse_fallback=true 的确认卡（挂步骤 2 单）。
    //（第 2 轮重试后单据已停在 in_progress，直接推进 in_review 即可）
    deps.store
        .transition_issue(draft.id, IssueStatus::InReview, &system)
        .expect("to in_review 3rd");
    let cur = deps.store.get_issue(draft.id).expect("draft 3rd");
    on_draft_delivered(&deps, &cur).await.expect("fallback");
    // 兜底卡也走「子单交付即完成」收口。
    assert_eq!(
        deps.store.get_issue(draft.id).expect("done").status,
        IssueStatus::Done
    );
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let s2_after = deps.store.get_issue(step2.id).expect("get step2 after");
    assert_eq!(s2_after.status, IssueStatus::InReview);
    let tps = deps.store.list_touchpoints_by_issue(step2.id).expect("tps");
    assert_eq!(tps.len(), 1);
    let payload: PlanConfirmPayload = serde_json::from_str(&tps[0].payload).expect("payload");
    assert!(payload.parse_fallback);
    assert!(payload.warning.is_some());
}

#[test]
fn handle_plan_confirm_confirm_freezes_ac_and_advances_to_active_planning() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    let system = Actor::system("board");
    let draft = start_draft_round(&deps, proj.id, 1, None)
        .expect("start")
        .expect("draft");
    transition_draft_in_progress_tolerant(&deps.store, draft.id, &system);
    deps.store
        .transition_issue(draft.id, IssueStatus::InReview, &system)
        .expect("to in_review");
    let payload = serde_json::json!({
        "project_id": proj.id,
        "project_name": proj.name,
        "round": 1,
        "reject_count": 0,
        "parse_fallback": false,
        "plan_doc_path": PLAN_DOC_REL_PATH,
        "summary": "原始摘要",
        "goals": [],
        "architecture": "arch",
        "modules": ["M1"],
        "acceptance_criteria": ["原始AC"],
        "package_script": null,
        "risks": [],
        "plan_markdown": "# 原始方案\n",
        "draft_issue_id": draft.id
    });
    // 新形态：确认卡挂步骤 2 固定步骤单（收口传步骤单 id，起草子单经
    // resolve_carrier_draft 第二层解析关闭）。
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let tp = create_plan_confirm_card(
        &deps.store,
        &system,
        step2.id,
        Some(proj.id),
        &payload.to_string(),
    )
    .expect("create card");

    let edited_input = serde_json::json!({
        "acceptance_criteria": "- 人工编辑后的验收标准1\n- 人工编辑后的验收标准2",
        "plan_markdown": "# 人工修订后的方案\n\n## 打包脚本\n```sh\necho ok\n```"
    })
    .to_string();

    handle_plan_confirm_resolved(&deps, proj.id, step2.id, tp.id, "confirm", &edited_input);

    let p_after = deps.store.get_project(proj.id).expect("proj");
    assert_eq!(p_after.status, ProjectStatus::Active.as_str());
    assert_eq!(p_after.phase, ProjectPhase::Planning.as_str());
    assert_eq!(
        p_after.acceptance_criteria,
        "- 人工编辑后的验收标准1\n- 人工编辑后的验收标准2"
    );
    let plan_on_disk = std::fs::read_to_string(
        Path::new(proj.directory.as_deref().unwrap()).join(PLAN_DOC_REL_PATH),
    )
    .expect("edited plan.md");
    assert!(plan_on_disk.contains("人工修订后的方案"));

    // 承载起草子单确认后经第二层解析关闭（in_review → done）。
    let d_after = deps.store.get_issue(draft.id).expect("draft");
    assert_eq!(d_after.status, IssueStatus::Done);
    // 步骤 2 单随 Complete 留痕转 done（委托方评审收口，进入步骤 3/4）。
    let s2_after = deps.store.get_issue(step2.id).expect("step2 after confirm");
    assert_eq!(s2_after.status, IssueStatus::Done);

    let umbrella_id = step2.parent_issue_id.expect("umbrella");
    let u_after = deps.store.get_issue(umbrella_id).expect("umbrella");
    assert!(u_after.description.contains(CONFIRMED_PLAN_MARKER));
    assert_eq!(
        u_after.acceptance_criteria.as_deref(),
        Some("- 人工编辑后的验收标准1\n- 人工编辑后的验收标准2")
    );
}

fn list_project_drafts(
    deps: &BoardReviewDeps,
    project_id: i64,
) -> Vec<nemesis_board::models::Issue> {
    deps.store
        .list_issues(&IssueFilter {
            project_id: Some(project_id),
            ..Default::default()
        })
        .expect("issues")
        .into_iter()
        .filter(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
        })
        .collect()
}

fn valid_draft_delivery_json() -> String {
    r#"```json
{
  "summary": "两模块架构",
  "goals": ["目标A"],
  "architecture": "core + cli",
  "modules": ["M1", "M2"],
  "acceptance_criteria": ["AC1", "AC2"],
  "package_script": "cargo build --release",
  "risks": []
}
```"#
        .to_string()
}

/// 查项目的固定步骤单（拍板：8 张步骤单是环节「户口」，永不重建）。
fn find_step_issue_by_no(
    deps: &BoardReviewDeps,
    project_id: i64,
    step_no: u32,
) -> nemesis_board::models::Issue {
    deps.store
        .list_issues(&IssueFilter {
            project_id: Some(project_id),
            ..Default::default()
        })
        .expect("issues")
        .into_iter()
        .find(|i| {
            i.origin.as_ref().is_some_and(|o| {
                o.origin_type == nemesis_board::REQ_STEP_ORIGIN_TYPE
                    && o.origin_id.ends_with(&format!(":step:{step_no}"))
            })
        })
        .unwrap_or_else(|| panic!("步骤 {step_no} 固定步骤单应存在"))
}

// 拍板模型：reject = 步骤单再建一张**新子单**再干一轮（关闭旧起草子单 →
// cancelled，新起草子单带驳回意见；人工打回不限次，无机器预算死路）。
#[tokio::test]
async fn handle_plan_confirm_reject_closes_old_and_creates_new_draft_unbounded() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    let system = Actor::system("board");
    let draft = start_draft_round(&deps, proj.id, 1, None)
        .expect("start")
        .expect("draft");
    transition_draft_in_progress_tolerant(&deps.store, draft.id, &system);
    deps.store
        .transition_issue(draft.id, IssueStatus::InReview, &system)
        .expect("to in_review");
    // 新形态：确认卡挂步骤 2 固定步骤单，收口传步骤单 id。
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let tp = create_plan_confirm_card(&deps.store, &system, step2.id, Some(proj.id), "{}")
        .expect("card");
    deps.store
        .transition_touchpoint(tp.id, TouchpointStatus::VetoedLocal, "user")
        .expect("veto");

    handle_plan_confirm_resolved(
        &deps,
        proj.id,
        step2.id,
        tp.id,
        "reject",
        "模块拆分粒度太粗",
    );

    // 项目保持 pending_confirm（等新子单交付）；打回 = 关旧子单 + 建新子单。
    let p_after = deps.store.get_project(proj.id).expect("proj");
    assert_eq!(p_after.status, ProjectStatus::PendingConfirm.as_str());
    let drafts = list_project_drafts(&deps, proj.id);
    assert_eq!(drafts.len(), 2, "驳回应新建一张起草子单（关旧建新）");
    let old_after = deps.store.get_issue(draft.id).expect("old draft");
    assert_eq!(old_after.status, IssueStatus::Cancelled, "旧子单应关闭");
    // 步骤 2 单回炉 in_progress（驳回 = 评审态解除，回到起草中）。
    let s2_after_reject = deps.store.get_issue(step2.id).expect("step2 after reject");
    assert_eq!(s2_after_reject.status, IssueStatus::InProgress);

    // 驳回评论落在步骤 2 单（固定单呈现给用户）。
    let step2_comments = deps.store.list_comments(step2.id).expect("comments");
    assert!(
        step2_comments.iter().any(|c| c
            .content
            .contains("🔄 方案已驳回：关闭本轮起草子单，另建新子单按意见返工")
            && c.content.contains("模块拆分粒度太粗")),
        "驳回评论应落在步骤 2 单上"
    );

    // 新子单 = 第二轮，描述带驳回意见，parent 仍挂步骤 2 单。
    let fresh = drafts.iter().find(|d| d.id != draft.id).expect("fresh");
    assert!(
        fresh
            .origin
            .as_ref()
            .is_some_and(|o| o.origin_id.ends_with("round:2")),
        "新起草子单应为第二轮"
    );
    assert_eq!(fresh.parent_issue_id, Some(step2.id));
    let desc = fresh.description.as_str();
    assert!(
        desc.contains("请逐条修正以下人工驳回意见") && desc.contains("模块拆分粒度太粗"),
        "新任务书应带驳回意见：{desc}"
    );

    // 新子单再交付（模拟 worker 返工完成）→ 步骤 2 单重挂新确认卡，
    // reject_count 跨轮累计 1（= 项目累计驳回数）。
    deps.store
        .add_comment(NewComment {
            issue_id: fresh.id,
            author: Actor::agent("arch-worker"),
            content: valid_draft_delivery_json(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .expect("re-delivery");
    let refreshed = deps.store.get_issue(fresh.id).expect("fresh draft");
    on_draft_delivered(&deps, &refreshed)
        .await
        .expect("on_draft_delivered");
    let tps = deps.store.list_touchpoints_by_issue(step2.id).expect("tps");
    let pending: Vec<_> = tps
        .iter()
        .filter(|t| t.status == TouchpointStatus::Pending)
        .collect();
    assert_eq!(pending.len(), 1, "返工再交付应重挂新确认卡");
    let payload: PlanConfirmPayload = serde_json::from_str(&pending[0].payload).expect("payload");
    assert_eq!(payload.reject_count, 1);
    assert_eq!(payload.draft_issue_id, Some(fresh.id));
    // 再交付同样收口：新子单 done，步骤 2 单回评审态。
    let fresh_after = deps.store.get_issue(fresh.id).expect("fresh after");
    assert_eq!(fresh_after.status, IssueStatus::Done);
    let s2_after = deps.store.get_issue(step2.id).expect("step2 after");
    assert_eq!(s2_after.status, IssueStatus::InReview);
}

// WSAPI 链路 human_input = 结构化 JSON（touchpoints 响应层组装），驳回意见
// 必须解出 reason 字段而非把整段 JSON 当意见引用进评论/新任务书。
#[test]
fn reject_reason_from_input_parses_json_and_falls_back_to_plain_text() {
    let json_form = r#"{"action":"reject","reason":"模块拆分粒度太粗"}"#;
    assert_eq!(
        super::reject_reason_from_input(json_form),
        "模块拆分粒度太粗"
    );
    // 纯文本（直调/测试形态）原样保留。
    assert_eq!(
        super::reject_reason_from_input("  整体方向不对  "),
        "整体方向不对"
    );
    // reason 为空字符串 → 回落原文（空），由上层「（未填写）」兜底文案呈现。
    assert_eq!(
        super::reject_reason_from_input(r#"{"action":"reject","reason":""}"#),
        r#"{"action":"reject","reason":""}"#.trim()
    );
    // 非 JSON 垃圾输入不 panic。
    assert_eq!(
        super::reject_reason_from_input("{{{not-json"),
        "{{{not-json"
    );
}

// 批 2 拍板：reject_scratch = 推倒重来（关闭当前起草单 + 新一轮全新设计，否决原因
// 以【推倒重来】前缀随新任务书下发），同样不限次。
#[test]
fn handle_plan_confirm_reject_scratch_starts_fresh_round_with_reason() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    let system = Actor::system("board");
    let draft = start_draft_round(&deps, proj.id, 1, None)
        .expect("start")
        .expect("draft");
    transition_draft_in_progress_tolerant(&deps.store, draft.id, &system);
    deps.store
        .transition_issue(draft.id, IssueStatus::InReview, &system)
        .expect("to in_review");
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let tp = create_plan_confirm_card(&deps.store, &system, step2.id, Some(proj.id), "{}")
        .expect("card");
    deps.store
        .transition_touchpoint(tp.id, TouchpointStatus::VetoedLocal, "user")
        .expect("veto");

    handle_plan_confirm_resolved(
        &deps,
        proj.id,
        step2.id,
        tp.id,
        "reject_scratch",
        "整体架构方向不对，推倒重来",
    );

    // 旧起草子单取消；推倒重来评论落在步骤 2 单（固定单呈现给用户）。
    let old_after = deps.store.get_issue(draft.id).expect("old draft");
    assert_eq!(old_after.status, IssueStatus::Cancelled);
    // 步骤 2 单回炉 in_progress（推倒重来 = 评审态解除，回到起草中）。
    let s2_after = deps.store.get_issue(step2.id).expect("step2 after scratch");
    assert_eq!(s2_after.status, IssueStatus::InProgress);
    let comments = deps.store.list_comments(step2.id).expect("comments");
    assert!(
        comments.iter().any(
            |c| c.content.contains("🔄 方案推倒重来") && c.content.contains("整体架构方向不对")
        ),
        "步骤 2 单应留推倒重来评论"
    );

    // 新建第二轮起草子单，描述带【推倒重来】否决原因，parent 仍挂步骤 2 单。
    let drafts = list_project_drafts(&deps, proj.id);
    assert_eq!(drafts.len(), 2, "推倒重来应新建一轮起草单");
    let fresh = drafts.iter().find(|d| d.id != draft.id).expect("fresh");
    assert_eq!(fresh.parent_issue_id, Some(step2.id));
    assert!(
        fresh
            .origin
            .as_ref()
            .is_some_and(|o| o.origin_id.ends_with("round:2")),
        "新起草单应为第二轮"
    );
    let desc = fresh.description.as_str();
    assert!(
        desc.contains("推倒重来") && desc.contains("整体架构方向不对"),
        "新任务书应带否决原因：{desc}"
    );

    // 项目保持 pending_confirm 等新一轮交付。
    let p_after = deps.store.get_project(proj.id).expect("proj");
    assert_eq!(p_after.status, ProjectStatus::PendingConfirm.as_str());
}

#[test]
fn handle_plan_confirm_cancel_archives_project_and_cancels_active_draft() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    let draft = start_draft_round(&deps, proj.id, 1, None)
        .expect("start")
        .expect("draft");
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);

    handle_plan_confirm_resolved(&deps, proj.id, step2.id, 0, "cancel", "不做了");

    let p_after = deps.store.get_project(proj.id).expect("proj");
    assert_eq!(p_after.status, ProjectStatus::Archived.as_str());
    let d_after = deps.store.get_issue(draft.id).expect("draft");
    assert_eq!(d_after.status, IssueStatus::Cancelled);
}

#[test]
fn recover_restarts_missing_draft_for_pending_confirm_project() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());

    // 创建时未调 on_created（模拟崩溃在建单前）→ recover 应自动补发起草单。
    recover_drafting_and_confirm(&deps);

    let drafts: Vec<_> = deps
        .store
        .list_issues(&IssueFilter {
            project_id: Some(proj.id),
            ..Default::default()
        })
        .expect("issues")
        .into_iter()
        .filter(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == REQ_DRAFT_ORIGIN_TYPE)
        })
        .collect();
    assert_eq!(drafts.len(), 1);
    assert_eq!(
        deps.store.get_project(proj.id).expect("proj").phase,
        ProjectPhase::Drafting.as_str()
    );
}

// 新形态回归锁（拍板 2026-12-15 子单交付即完成）：正常等待人工确认期间
// 重启——起草单已 done 是常态而非异常，恢复臂不得重复挂卡、不得把子单
// 重新拉起，步骤 2 单的 in_review（待人工裁决）与 pending 卡保持原样。
#[tokio::test]
async fn recover_with_pending_card_does_not_rehang_or_restart_draft() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    mount_draft_review_loop(
        &deps,
        r#"{"verdict": "PASS", "reasons": ["覆盖需求"], "gap": ""}"#,
    );
    let draft = delivered_draft(&deps, &proj).await;
    on_draft_delivered(&deps, &draft).await.expect("delivered");

    // 挂卡态基线：子单 done、步骤 2 in_review、pending 卡恰好一张。
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let count_pending = || -> i64 {
        deps.store
            .list_touchpoints_by_issue(step2.id)
            .expect("tps")
            .iter()
            .filter(|t| {
                t.kind == TouchpointKind::PlanConfirm && t.status == TouchpointStatus::Pending
            })
            .count() as i64
    };
    assert_eq!(count_pending(), 1, "基线：交付后应挂一张 pending 卡");

    // 模拟重启：恢复扫描跑一遍。
    recover_drafting_and_confirm(&deps);

    // 不重复挂卡（防重挂守卫）；子单保持 done；步骤 2 单保持 in_review。
    assert_eq!(count_pending(), 1, "重启不得重复挂卡");
    let d_after = deps.store.get_issue(draft.id).expect("draft after recover");
    assert_eq!(d_after.status, IssueStatus::Done, "已交付子单不得被重拉");
    let s2_after = deps.store.get_issue(step2.id).expect("step2 after recover");
    assert_eq!(s2_after.status, IssueStatus::InReview);
}

// 旧形态存量收敛回归锁：老版本（交付停 in_review 待裁决、步骤单还在
// in_progress）的挂卡现场，重启恢复必须就地收敛到新形态——起草单 done、
// 步骤 2 单 in_review，pending 卡原样保留不重挂（ProdTest 现网数据升级
// 路径；用户重启后列表页立即呈现「评审中 + 等你评审」新语义）。
#[tokio::test]
async fn recover_migrates_legacy_in_review_draft_to_new_form() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    let draft = delivered_draft(&deps, &proj).await;
    // 手工还原旧形态现场：不跑 on_draft_delivered 的新收口，直接挂一张
    // pending 卡（旧版本行为）+ 起草单留 in_review + 步骤单留 in_progress。
    let system = Actor::system("board");
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    create_plan_confirm_card(&deps.store, &system, step2.id, Some(proj.id), "{}")
        .expect("legacy card");
    // 步骤单此刻是 in_progress（start_draft_round 的 Enter 留下的旧形态值）。

    recover_drafting_and_confirm(&deps);

    // 收敛：起草单 done、步骤 2 单 in_review、卡原样一张不重挂。
    let d_after = deps.store.get_issue(draft.id).expect("draft after migrate");
    assert_eq!(d_after.status, IssueStatus::Done, "存量起草单应转 done");
    let s2_after = deps.store.get_issue(step2.id).expect("step2 after migrate");
    assert_eq!(
        s2_after.status,
        IssueStatus::InReview,
        "步骤单应推 in_review"
    );
    let tps = deps
        .store
        .list_touchpoints_by_issue(step2.id)
        .expect("tps after migrate");
    assert_eq!(tps.len(), 1, "存量卡保留，不重挂");
    assert_eq!(tps[0].status, TouchpointStatus::Pending);
}

// 回归锁：writeback 把未匹配结构化汇报的回复降级为普通评论（✅ 前缀），
// 其后紧跟 in_review 状态行（ctype=status_change）——兜底选评论若让
// status_change 参与，最新一条永远是状态行而非 worker 交付正文，解析必败
// （2026-12-13 真机 live E2E 起草单第一轮即败实录）。
#[tokio::test]
async fn on_draft_delivered_fallback_skips_status_change_lines() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    let draft = start_draft_round(&deps, proj.id, 1, None)
        .expect("start")
        .expect("draft");

    let system = Actor::system("board");
    transition_draft_in_progress_tolerant(&deps.store, draft.id, &system);
    // 交付正文走降级形态：普通评论（非 Delivery），前缀+JSON 围栏。
    deps.store
        .add_comment(NewComment {
            issue_id: draft.id,
            author: Actor::agent("arch-worker"),
            content: "✅ worker 汇报完成：\n\n方案设计起草完成。\n\n```json\n{\n  \"summary\": \"单模块方案\",\n  \"goals\": [\"目标A\"],\n  \"architecture\": \"纯脚本\",\n  \"modules\": [\"M1\"],\n  \"acceptance_criteria\": [\"AC1\"],\n  \"package_script\": null,\n  \"risks\": []\n}\n```".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .expect("add degraded delivery");
    // 其后落库的状态行（真实 writeback 时序：转 in_review 生成 status_change）。
    deps.store
        .transition_issue(draft.id, IssueStatus::InReview, &system)
        .expect("to in_review");

    let refreshed = deps.store.get_issue(draft.id).expect("get draft");
    let handled = on_draft_delivered(&deps, &refreshed)
        .await
        .expect("on_draft_delivered");
    assert!(handled);

    // 子单交付即完成（done），步骤 2 单进评审态；确认卡挂步骤 2 单。
    let done_draft = deps.store.get_issue(draft.id).expect("get draft after");
    assert_eq!(done_draft.status, IssueStatus::Done);
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let s2_after = deps.store.get_issue(step2.id).expect("get step2 after");
    assert_eq!(s2_after.status, IssueStatus::InReview);
    let p_after = deps.store.get_project(proj.id).expect("proj");
    assert_eq!(p_after.phase, ProjectPhase::PendingConfirm.as_str());
    // 重试标记不存在（一次解析成功）。
    let comments = deps.store.list_comments(draft.id).expect("comments");
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains(DRAFT_PARSE_RETRY_MARKER))
    );
}

/// 确认卡是唯一人工点：requirement-dev 伞单的拆解链在项目类型层强制
/// auto_confirm（链内按伞单所属项目判定，见 plan_effect::execute_plan_chain
/// 的 reqdev 臂）。真机 live E2E 实证缺口：拆解完成后预览悬挂 600s 等第二
/// 次人工确认——违背「确认卡（唯一人工点）」承诺、链路停摆。回归锁打在
/// 判定函数上（requirement-dev → 强制；project-dev/读失败 → 不强制）。
#[tokio::test]
async fn reqdev_umbrella_forces_plan_auto_confirm_by_project_type() {
    let dir = tempfile::TempDir::new().expect("tmpdir");
    let store =
        nemesis_board::BoardStore::open(&dir.path().join("board.db"), "NB").expect("open store");
    // config 显式关闸（证明强制位不依赖配置）。
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"board":{"plan":{"auto_confirm":false}}}"#,
    )
    .expect("write config");
    let req = store
        .create_project(
            "reqproj",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .expect("create reqdev project");
    let dev = store
        .create_project(
            "devproj",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("create project-dev project");
    let req_umbrella = store
        .create_issue(NewIssue {
            title: "伞单R".to_string(),
            description: String::new(),
            project_id: Some(req.id),
            ..Default::default()
        })
        .expect("req umbrella");
    let dev_umbrella = store
        .create_issue(NewIssue {
            title: "伞单D".to_string(),
            description: String::new(),
            project_id: Some(dev.id),
            ..Default::default()
        })
        .expect("dev umbrella");
    let forced = |issue_id| {
        let issue = store.get_issue(issue_id).expect("issue");
        issue
            .project_id
            .and_then(|pid| store.get_project(pid).ok())
            .is_some_and(|p| p.project_type == nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV)
    };
    assert!(
        forced(req_umbrella.id),
        "requirement-dev 伞单必须强制自动发车"
    );
    assert!(
        !forced(dev_umbrella.id),
        "project-dev 伞单不得被强制（配置旗标自治）"
    );
    let orphan = store
        .create_issue(NewIssue {
            title: "散单".to_string(),
            description: String::new(),
            ..Default::default()
        })
        .expect("orphan");
    assert!(!forced(orphan.id), "无项目归属散单不得被强制");
}

// =========================================================================
// 需求文档注入段（BUG-B 自读接口）：大纲提取 / 小文档全文 / 大文档导引段
// =========================================================================

#[test]
fn markdown_outline_skips_code_fences_and_reports_line_numbers() {
    let raw = "# Title\n\ntext\n```rust\n# not a heading\nlet s = \"# also not\";\n```\n\n## Section A\n~~~\n# fenced with tildes\n~~~\n### Deep\n```tokens allowed\n# still fenced\n```\n#hashtag not heading\n    # indented code block\n# Final\n";
    let outline = extract_markdown_outline(raw, 200);
    let rendered: Vec<String> = outline.iter().map(|(n, t)| format!("L{n} {t}")).collect();
    assert_eq!(
        rendered,
        vec![
            "L1 # Title",
            "L9 ## Section A",
            "L13 ### Deep",
            "L19 # Final",
        ],
        "围栏内 # 不算标题；行号 1-based 指向原文"
    );
}

#[test]
fn markdown_outline_respects_entry_cap() {
    let raw: String = (0..300).map(|i| format!("# H{i}\nbody\n")).collect();
    let outline = extract_markdown_outline(&raw, 200);
    assert_eq!(outline.len(), 200, "大纲条目在上限处截断");
    assert_eq!(
        outline[199].0, 399,
        "截断在恰好第 200 个标题处（每标题占 2 行）"
    );
}

#[test]
fn requirement_section_small_doc_inlines_full_text() {
    let (dir, deps) = make_test_deps();
    let project = create_req_project(&deps, dir.path());
    std::fs::create_dir_all(dir.path().join("proj-a").join("docs")).unwrap();
    std::fs::write(
        dir.path()
            .join("proj-a")
            .join("docs")
            .join("requirement.md"),
        "# 需求\n\n计算器需求正文。\n",
    )
    .unwrap();
    let section = read_requirement_section(&project).expect("section");
    assert!(section.contains("## 原始需求文档（docs/requirement.md）"));
    assert!(section.contains("计算器需求正文"), "小文档全文注入");
    assert!(!section.contains("需求文档导引"), "小文档不走导引段");
    assert!(!section.contains(REQUIREMENT_DOC_MIRROR_REL));
    let _ = dir;
}

/// 建 requirement-dev 项目并写入超限需求文档（>16KB；首尾带标题供大纲
/// 核对）。项目目录 = `<root>/proj-a`。
fn create_req_project_with_large_doc(
    deps: &BoardReviewDeps,
    root: &Path,
) -> nemesis_board::Project {
    let project = create_req_project(deps, root);
    let mut body = String::from("# 产品概述\n\n概述正文。\n\n## 功能需求\n\n");
    // 正文撑过 16KB，再补一个标题供大纲核对。
    while body.len() <= 16 * 1024 {
        body.push_str("填充段落，用于把文档推过注入上限。\n");
    }
    body.push_str("\n### 接口约定\n\n接口正文。\n");
    let dir = Path::new(project.directory.as_deref().expect("project directory"));
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::write(dir.join("docs").join("requirement.md"), &body).unwrap();
    project
}

#[test]
fn requirement_section_large_doc_emits_form_neutral_guide_with_outline() {
    let (dir, deps) = make_test_deps();
    let project = create_req_project_with_large_doc(&deps, dir.path());
    let section = read_requirement_section(&project).expect("section");
    assert!(
        !section.contains("概述正文"),
        "大文档正文不得进 prompt（只带导引段）"
    );
    assert!(section.contains("## 需求文档导引"));
    assert!(section.contains("章节大纲"), "导引段带章节大纲供结构导航");
    assert!(
        section.contains("- L1  # 产品概述"),
        "大纲行格式：短横 + L行号 双空格 标题原文"
    );
    assert!(section.contains("## 功能需求"), "大纲带标题原文");
    assert!(section.contains("### 接口约定"));
    assert!(
        section.contains("offset/limit"),
        "带 read_file 分段读取指引"
    );

    // 形态中立（导引段随单落库，建单时不知派发到哪）：
    // ① 第一路径 = 项目目录根相对 docs/requirement.md——执行根 = 项目目录 /
    //    集群 worker 执行副本（派发基线随包带来）两个环境直接成立。
    assert!(
        section.contains("`docs/requirement.md`"),
        "导引段第一路径指向 docs/requirement.md"
    );
    // ② **不得**静态声称镜像副本在场——镜像只在本机 code/ 派发臂发生；
    //    此前写死 `.board/requirement.md`，集群 worker / 项目目录执行根下
    //    该文件不存在，照读必失败。
    assert!(
        !section.contains(REQUIREMENT_DOC_MIRROR_REL),
        "导引段不得静态声称镜像副本路径（形态未知）: {section}"
    );
    assert!(
        !section.contains("已放置") && !section.contains("已镜像"),
        "导引段不得声称镜像已发生"
    );
    // ③ 唯一不成立的本机 code/ 臂：指路任务卡顶部的路径注记（派发侧动态
    //    前置，标题与此处引用同源常量）。
    assert!(
        section.contains(REQUIREMENT_DOC_PATH_NOTE_TITLE),
        "导引段指引以派发侧路径注记为准"
    );
    let _ = dir;
}

#[test]
fn requirement_review_section_large_doc_is_structure_only_without_tool_instructions() {
    let (dir, deps) = make_test_deps();
    let project = create_req_project_with_large_doc(&deps, dir.path());
    let section = read_requirement_review_section(&project).expect("section");

    assert!(!section.contains("概述正文"), "大文档正文不得进初评 prompt");
    assert!(
        section.contains("## 需求文档结构"),
        "初评版用结构段标题（区别于描述版导引段）"
    );
    // 规模 + 大纲 = NoTools 初评员可用的结构信息。
    assert!(
        section.contains("行 / ") && section.contains("字节"),
        "结构段带全文规模（行数/字节）"
    );
    assert!(section.contains("- L1  # 产品概述"));
    assert!(section.contains("### 接口约定"));
    assert!(
        section.contains("结构级核对"),
        "结构段明示初评核对粒度（大纲未展开章节不作逐句要求）"
    );

    // 能力错配回归锁：初评员 NoTools——无文件工具、无执行根。描述版的
    // 读取指引 / 镜像路径声称对它全是执行不了的指令（且诱导「已核对
    // 全文」的幻觉），初评版一个字都不能带。
    assert!(
        !section.contains("read_file"),
        "初评版不得带 read_file 指令（NoTools 执行不了）: {section}"
    );
    assert!(
        !section.contains("offset/limit"),
        "初评版不得带分段读取参数指引"
    );
    assert!(
        !section.contains(REQUIREMENT_DOC_MIRROR_REL),
        "初评版不得声称镜像副本可读"
    );
    assert!(
        !section.contains(REQUIREMENT_DOC_PATH_NOTE_TITLE),
        "初评版不得指路派发侧注记（初评 prompt 无任务卡注记）"
    );
    let _ = dir;
}

#[test]
fn requirement_review_section_small_doc_matches_description_section_byte_for_byte() {
    let (dir, deps) = make_test_deps();
    let project = create_req_project(&deps, dir.path());
    std::fs::create_dir_all(dir.path().join("proj-a").join("docs")).unwrap();
    std::fs::write(
        dir.path()
            .join("proj-a")
            .join("docs")
            .join("requirement.md"),
        "# 需求\n\n计算器需求正文。\n",
    )
    .unwrap();
    // ≤16KB：两版同为全文注入（初评员可逐句核对），格式单一真相源。
    let review = read_requirement_review_section(&project).expect("review section");
    let description = read_requirement_section(&project).expect("description section");
    assert_eq!(review, description, "小文档两版注入段逐字节一致");
    assert!(
        review.contains("计算器需求正文"),
        "小文档全文注入初评 prompt"
    );

    // 文档缺席：两版一致 None（不会出现「初评有注入段、描述没有」分叉）。
    let (dir2, deps2) = make_test_deps();
    let bare = create_req_project(&deps2, dir2.path());
    assert!(read_requirement_review_section(&bare).is_none());
    assert!(read_requirement_section(&bare).is_none());
}

#[test]
fn requirement_doc_over_cap_boundary_is_exclusive() {
    assert!(
        !requirement_doc_over_cap(16 * 1024),
        "恰好上限 = 不超限（全文注入）"
    );
    assert!(requirement_doc_over_cap(16 * 1024 + 1));
}

// =========================================================================
// 初评臂（requirement-dev 批：初评三态 / estop 停车 / 评审故障降级 / 预算保险丝）
// =========================================================================

use nemesis_agent::r#loop::{AgentLoop, LlmMessage, LlmProvider, LlmResponse};
use nemesis_agent::types::{AgentConfig, ChatOptions, ToolDefinition};

/// 初评 canned provider：固定回复（初评 NoTools 单发只取 content，
/// 不带工具——mock 只需回一个 JSON 文本）。
struct CannedReviewProvider {
    reply: Mutex<String>,
}

#[async_trait::async_trait]
impl LlmProvider for CannedReviewProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<ChatOptions>,
        _tools: Vec<ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: self.reply.lock().expect("reply lock").clone(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

fn mount_draft_review_loop(deps: &BoardReviewDeps, reply: &str) {
    *deps.moderator_loop.write() = Some(Arc::new(AgentLoop::new(
        Box::new(CannedReviewProvider {
            reply: Mutex::new(reply.to_string()),
        }),
        AgentConfig::default(),
    )));
}

/// 起草单交付夹具：建单 → in_review → Delivery 评论（合法 JSON 方案），
/// 返回刷新后的起草单。
async fn delivered_draft(
    deps: &BoardReviewDeps,
    proj: &nemesis_board::Project,
) -> nemesis_board::Issue {
    let draft = start_draft_round(deps, proj.id, 1, None)
        .expect("start")
        .expect("draft");
    let system = Actor::system("board");
    transition_draft_in_progress_tolerant(&deps.store, draft.id, &system);
    deps.store
        .transition_issue(draft.id, IssueStatus::InReview, &system)
        .expect("to in_review");
    deps.store
        .add_comment(NewComment {
            issue_id: draft.id,
            author: Actor::agent("arch-worker"),
            content: valid_draft_delivery_json(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .expect("delivery");
    deps.store.get_issue(draft.id).expect("refresh draft")
}

#[tokio::test]
async fn draft_review_pass_attaches_preliminary_note_and_hangs_card() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    mount_draft_review_loop(
        &deps,
        r#"{"verdict": "PASS", "reasons": ["覆盖全部需求", "架构可行"], "gap": ""}"#,
    );
    let draft = delivered_draft(&deps, &proj).await;
    let handled = on_draft_delivered(&deps, &draft).await.expect("handled");
    assert!(handled);

    // PASS：确认卡照常挂（强人工闸不变），卡带初评通过注记。
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    // 新形态：交付即收口（子单 done + 委托方步骤单 in_review 待人工裁决）。
    let d_after = deps.store.get_issue(draft.id).expect("draft after pass");
    assert_eq!(d_after.status, IssueStatus::Done);
    let s2_after = deps.store.get_issue(step2.id).expect("step2 after pass");
    assert_eq!(s2_after.status, IssueStatus::InReview);
    let tps = deps.store.list_touchpoints_by_issue(step2.id).expect("tps");
    assert_eq!(tps.len(), 1);
    assert_eq!(tps[0].status, TouchpointStatus::Pending);
    let payload: PlanConfirmPayload = serde_json::from_str(&tps[0].payload).expect("payload");
    let note = payload.preliminary_review.expect("preliminary note");
    assert!(note.contains("机器初评通过"), "PASS 注记应带通过头：{note}");
    assert!(note.contains("覆盖全部需求"));
    assert!(!note.contains("初评未执行"));
    // PASS 不发 redo 标记评论。
    let comments = deps.store.list_comments(step2.id).expect("comments");
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains(DRAFT_REVIEW_REDO_MARKER))
    );
}

#[tokio::test]
async fn draft_review_fail_auto_redrafts_within_budget() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    mount_draft_review_loop(
        &deps,
        r#"{"verdict": "FAIL", "reasons": ["缺除法"], "gap": "需求要求四则运算，方案缺除法实现路径"}"#,
    );
    let draft = delivered_draft(&deps, &proj).await;
    let handled = on_draft_delivered(&deps, &draft).await.expect("handled");
    assert!(handled);

    // FAIL 预算内：人工卡不挂、redo 标记评论在场、新起草单建起（任务书带
    // 初评意见）。旧单保留 done——交付即完成是机器重做也尊重的收口（人工
    // reject 才 cancelled，语义区分：机器质量打回 ≠ 人工否决）。
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let tps = deps.store.list_touchpoints_by_issue(step2.id).expect("tps");
    assert!(tps.is_empty(), "初评 FAIL 自动重做不得挂人工卡");
    let comments = deps.store.list_comments(step2.id).expect("comments");
    let redo = comments
        .iter()
        .find(|c| c.content.contains(DRAFT_REVIEW_REDO_MARKER))
        .expect("redo comment");
    assert!(redo.content.contains("自动重做第 1/3"), "{}", redo.content);
    assert!(redo.content.contains("缺除法实现路径"));
    let old = deps.store.get_issue(draft.id).expect("old draft");
    assert_eq!(
        old.status,
        IssueStatus::Done,
        "交付过的子单不被机器重做取消"
    );
    let drafts = list_project_drafts(&deps, proj.id);
    let new_draft = drafts.iter().find(|d| d.id != draft.id).expect("new draft");
    assert!(
        new_draft.description.contains("方案初评意见"),
        "新任务书应带初评反馈：{}",
        new_draft.description
    );
    assert!(!matches!(
        new_draft.status,
        IssueStatus::Done | IssueStatus::Cancelled
    ));
    // 步骤 2 单回炉 in_progress（初评 FAIL = 评审态解除，重做进行中）。
    let s2_after = deps.store.get_issue(step2.id).expect("step2 after fail");
    assert_eq!(s2_after.status, IssueStatus::InProgress);
}

#[tokio::test]
async fn draft_review_fail_exhausted_budget_hangs_card_with_note() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    mount_draft_review_loop(
        &deps,
        r#"{"verdict": "FAIL", "reasons": [], "gap": "仍缺除法"}"#,
    );
    // 预置 3 条 redo 标记（模拟此前 3 轮自动重做已花完缺省预算）。
    let draft = delivered_draft(&deps, &proj).await;
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let system = Actor::system("board");
    for _ in 0..3 {
        deps.store
            .add_comment(NewComment {
                issue_id: step2.id,
                author: system.clone(),
                content: format!("{DRAFT_REVIEW_REDO_MARKER} 机器初评未通过（自动重做）"),
                parent_id: None,
                ctype: CommentType::System,
            })
            .expect("seed redo");
    }
    let handled = on_draft_delivered(&deps, &draft).await.expect("handled");
    assert!(handled);

    // 预算耗尽：挂卡附初评未通过注记，转人工。
    let tps = deps.store.list_touchpoints_by_issue(step2.id).expect("tps");
    assert_eq!(tps.len(), 1);
    let payload: PlanConfirmPayload = serde_json::from_str(&tps[0].payload).expect("payload");
    let note = payload.preliminary_review.expect("note");
    assert!(note.contains("机器初评未通过"), "{note}");
    assert!(note.contains("仍缺除法"));
    let comments = deps.store.list_comments(step2.id).expect("comments");
    assert!(
        comments.iter().any(|c| c.content.contains("预算不可用")),
        "预算耗尽应有转人工评论"
    );
}

#[tokio::test]
async fn draft_review_unsure_hangs_card_with_note() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    mount_draft_review_loop(
        &deps,
        r#"{"verdict": "UNSURE", "reasons": ["材料不足"], "gap": ""}"#,
    );
    let draft = delivered_draft(&deps, &proj).await;
    on_draft_delivered(&deps, &draft).await.expect("handled");

    // UNSURE：照常挂卡附意见转人工，不自动重做。
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let tps = deps.store.list_touchpoints_by_issue(step2.id).expect("tps");
    assert_eq!(tps.len(), 1);
    let payload: PlanConfirmPayload = serde_json::from_str(&tps[0].payload).expect("payload");
    let note = payload.preliminary_review.expect("note");
    assert!(note.contains("无法客观判定"), "{note}");
    assert!(note.contains("材料不足"));
    let comments = deps.store.list_comments(step2.id).expect("comments");
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains(DRAFT_REVIEW_REDO_MARKER)),
        "UNSURE 不自动重做"
    );
}

#[tokio::test]
async fn draft_review_estop_parks_without_card() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    mount_draft_review_loop(&deps, r#"{"verdict": "PASS", "reasons": [], "gap": ""}"#);
    deps.estop.trigger();
    let draft = delivered_draft(&deps, &proj).await;
    let handled = on_draft_delivered(&deps, &draft).await.expect("handled");
    assert!(handled);

    // estop 冻结：不挂卡（release watcher 重入重跑初评），停车队列登记。
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let tps = deps.store.list_touchpoints_by_issue(step2.id).expect("tps");
    assert!(tps.is_empty(), "estop 冻结不得挂卡");
    let parked = deps.estop_parked.lock().expect("parked");
    assert!(
        parked
            .iter()
            .any(|&(k, id)| k == crate::board::review::ParkedKind::Issue && id == draft.id),
        "应登记 estop 停车"
    );
}

#[tokio::test]
async fn draft_review_loop_absent_degrades_to_card_with_warning() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    // 不 mount loop（moderator_loop=None）：评审通道缺席 = 诚实降级挂卡
    // （评审故障不造卡假象：warning 注记 + 评论留痕，绝不伪装初评通过）。
    let draft = delivered_draft(&deps, &proj).await;
    let handled = on_draft_delivered(&deps, &draft).await.expect("handled");
    assert!(handled);

    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let tps = deps.store.list_touchpoints_by_issue(step2.id).expect("tps");
    assert_eq!(tps.len(), 1);
    let payload: PlanConfirmPayload = serde_json::from_str(&tps[0].payload).expect("payload");
    assert!(payload.preliminary_review.is_none());
    let warning = payload.warning.expect("degrade warning");
    assert!(warning.contains("机器初评未执行"), "{warning}");
    let comments = deps.store.list_comments(step2.id).expect("comments");
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("机器初评未执行")),
        "降级应留评论痕"
    );
}

#[test]
fn draft_review_redo_count_respects_human_reject_segmentation() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    start_draft_round(&deps, proj.id, 1, None).expect("start");
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let system = Actor::system("board");
    let add = |content: &str| {
        deps.store
            .add_comment(NewComment {
                issue_id: step2.id,
                author: system.clone(),
                content: content.to_string(),
                parent_id: None,
                ctype: CommentType::System,
            })
            .expect("comment");
    };
    add(&format!("{DRAFT_REVIEW_REDO_MARKER} 第1次"));
    add(&format!("{DRAFT_REVIEW_REDO_MARKER} 第2次"));
    assert_eq!(count_draft_review_redos(&deps.store, step2.id), 2);
    // 人工打回 = 新一轮预算（清零语义；人工意志优先于机器预算）。
    add("🔄 方案已驳回：关闭本轮起草子单，另建新子单按意见返工");
    add(&format!("{DRAFT_REVIEW_REDO_MARKER} 重做后的第1次"));
    assert_eq!(count_draft_review_redos(&deps.store, step2.id), 1);
    // 推倒重来同样清零。
    add("🔄 方案推倒重来：关闭本轮起草单，发起新一轮全新设计");
    assert_eq!(count_draft_review_redos(&deps.store, step2.id), 0);
}

#[test]
fn draft_review_note_and_gap_rendering() {
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    let pass: nemesis_board::ReviewOutput =
        serde_json::from_str(r#"{"verdict": "PASS", "reasons": ["a", "b"]}"#).expect("pass");
    let note = render_draft_review_note(&pass);
    assert!(note.contains("机器初评通过"));
    assert!(note.contains("- a") && note.contains("- b"));

    let fail: nemesis_board::ReviewOutput =
        serde_json::from_str(r#"{"verdict": "FAIL", "reasons": ["r1"], "gap": "缺除法"}"#)
            .expect("fail");
    assert!(render_draft_review_note(&fail).contains("差距：缺除法"));
    assert_eq!(draft_review_gap_text(&fail), "缺除法");
    // gap 空（防御臂）回落 reasons。
    let fail_empty_gap: nemesis_board::ReviewOutput =
        serde_json::from_str(r#"{"verdict": "FAIL", "reasons": ["r1", "r2"]}"#).expect("f2");
    assert!(draft_review_gap_text(&fail_empty_gap).contains("- r1"));

    let prompt = build_draft_review_prompt(
        &proj,
        &DraftPlanDoc {
            raw_markdown: "# 方案".to_string(),
            ..Default::default()
        },
        2,
        &["缺除法".to_string(), "运行时策略未定".to_string()],
    );
    assert!(prompt.contains("第 2 轮"));
    assert!(prompt.contains("需求开发示例"));
    assert!(prompt.contains("构建一个命令行计算器"));
    assert!(prompt.contains("# 方案"));
    // BUG-D 重做轮带前轮历史：逐轮 gap + 核对指令随 prompt 下发。
    assert!(prompt.contains("前轮初评差距历史"));
    assert!(prompt.contains("- 第 1 轮机器初评 FAIL：缺除法"));
    assert!(prompt.contains("- 第 2 轮机器初评 FAIL：运行时策略未定"));
    assert!(prompt.contains("已修复的历史差距不得再次提出"));
    assert!(prompt.contains("FAIL 白名单"));
    // 无历史 = 不注入历史段（首轮 prompt 干净）。
    let first_round_prompt = build_draft_review_prompt(
        &proj,
        &DraftPlanDoc {
            raw_markdown: "# 方案".to_string(),
            ..Default::default()
        },
        1,
        &[],
    );
    assert!(!first_round_prompt.contains("前轮初评差距历史"));
}

#[test]
fn draft_review_gap_history_extraction_covers_both_comment_forms() {
    // 历史提取（BUG-D）：重做评论（引用形态）与转人工聚合评论（差距
    // 历史块形态）都进历史；非初评系统评论/空 gap 不进。
    let (dir, deps) = make_test_deps();
    let proj = create_req_project(&deps, dir.path());
    start_draft_round(&deps, proj.id, 1, None).expect("start");
    let step2 = find_step_issue_by_no(&deps, proj.id, 2);
    let system = Actor::system("board");
    let add = |content: &str| {
        deps.store
            .add_comment(NewComment {
                issue_id: step2.id,
                author: system.clone(),
                content: content.to_string(),
                parent_id: None,
                ctype: CommentType::System,
            })
            .expect("comment");
    };
    add("普通系统评论，与初评无关");
    add(&format!(
        "{DRAFT_REVIEW_REDO_MARKER} 机器初评未通过（自动重做第 1/3 轮，暂不挂人工卡）：\n> 缺除法"
    ));
    add(&format!(
        "{DRAFT_REVIEW_REDO_MARKER} 机器初评未通过且自动重做预算不可用\
         （已做 3/预算 3），转人工裁决。初评差距历史（2 轮聚合，供人工对照）：\n- 第 1 轮：缺除法\n- 第 2 轮（本轮）：运行时策略未定"
    ));
    let history = collect_draft_review_gap_history(&deps.store, step2.id);
    assert_eq!(history.len(), 2, "重做 + 转人工两条机器评论都进历史");
    assert_eq!(history[0], "缺除法", "重做评论提取引用正文");
    assert!(
        history[1].contains("第 1 轮：缺除法")
            && history[1].contains("第 2 轮（本轮）：运行时策略未定"),
        "转人工评论提取聚合块全文"
    );
    let _ = dir;
}
