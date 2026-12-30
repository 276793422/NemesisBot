//! Board handler dispatch 级测试（裸命令名经 `handle_cmd`，统一闸门硬性项）。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use nemesis_board::models::priority;
#[allow(unused_imports)]
use nemesis_config::DispatchFallbackMode;
use nemesis_types::cluster::NodeRole;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

pub(super) fn make_ctx_with_board(dir: &std::path::Path) -> RequestContext {
    make_ctx_with_role(dir, NodeRole::Coordinator)
}

/// 按节点角色构造带 board 服务的上下文（role 现为元数据；测试用 Worker/
/// Coordinator 两态钉「写权限与 role 无关」）。
fn make_ctx_with_role(dir: &std::path::Path, role: NodeRole) -> RequestContext {
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    make_ctx_with_service(dir, nemesis_board::BoardService::new(Arc::new(store), role))
}

/// 按给定 service 构造上下文（讨论桥等 builder 注入形态的测试入口）。
fn make_ctx_with_service(
    dir: &std::path::Path,
    service: nemesis_board::BoardService,
) -> RequestContext {
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(dir.to_string_lossy().to_string()),
        home: Some(dir.to_string_lossy().to_string()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: Some(service),
    });
    RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: Some(dir.to_string_lossy().to_string()),
        home: Some(dir.to_string_lossy().to_string()),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

pub(super) fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-web-boardtest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

pub(super) async fn dispatch(
    ctx: &RequestContext,
    cmd: &str,
    data: serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    BoardHandler.handle_cmd(cmd, Some(data), ctx).await
}

#[tokio::test]
async fn test_issue_create_list_get_flow() {
    let dir = unique_dir("crud");
    let ctx = make_ctx_with_board(&dir);

    // create
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "修复登录", "priority": priority::HIGH }),
    )
    .await
    .expect("create should succeed");
    let issue = out.unwrap()["issue"].clone();
    assert_eq!(issue["number"], "NB-1");
    assert_eq!(issue["status"], "backlog");
    let id = issue["id"].as_i64().unwrap();

    // list（含查询过滤）
    let out = dispatch(&ctx, "issue.list", serde_json::json!({ "query": "登录" }))
        .await
        .unwrap();
    assert_eq!(out.unwrap()["total"], 1);
    let out = dispatch(&ctx, "issue.list", serde_json::json!({ "query": "不存在" }))
        .await
        .unwrap();
    assert_eq!(out.unwrap()["total"], 0);

    // get by id / by number（带 comments/activity/subscribers 聚合）
    let out = dispatch(&ctx, "issue.get", serde_json::json!({ "id": id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issue"]["id"], id);
    assert!(!out["issue"]["activity"].as_array().unwrap().is_empty());
    let out = dispatch(&ctx, "issue.get", serde_json::json!({ "number": "NB-1" }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issue"]["number"], "NB-1");

    // get 缺参 → 报错
    assert!(
        dispatch(&ctx, "issue.get", serde_json::json!({}))
            .await
            .is_err()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_issue_create_anchor_warning_field() {
    // 件①：建单 AC 含 `[CHECK] re:` 锚点 → 响应带 warning（锚点下放
    // 纪律提醒）；file: 锚点/无锚点 → 无 warning（父单层 file: 可实核）。
    let dir = unique_dir("create-anchor-warn");
    let ctx = make_ctx_with_board(&dir);

    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({
            "title": "含锚点单",
            "acceptance_criteria": "功能可用\n[CHECK] re:交付完成",
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        out["warning"].as_str().unwrap().contains("re: 锚点"),
        "含 re: 锚点建单必须带 warning: {out}"
    );

    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({
            "title": "file 锚点单",
            "acceptance_criteria": "[CHECK] file:docs/a.md exists",
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        out.get("warning").is_none(),
        "file: 锚点不在警示范围: {out}"
    );

    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "无锚点单" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        out.get("warning").is_none(),
        "无锚点建单不带 warning: {out}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_project_create_anchor_warning_field() {
    // 件①：项目 AC 含 re: 锚点 → 响应带 warning（项目层无交付文本，
    // 锚点在项目收口评审时必然失败）；无锚点 → 无 warning。
    let dir = unique_dir("project-anchor-warn");
    let ctx = make_ctx_with_board(&dir);

    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({
            "name": "锚点项目",
            "acceptance_criteria": "整体可用\n[CHECK] re:全部交付",
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        out["warning"].as_str().unwrap().contains("项目"),
        "含 re: 锚点建项目必须带 warning: {out}"
    );

    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "干净项目" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        out.get("warning").is_none(),
        "无锚点项目不带 warning: {out}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_confirm_plan_anchor_downgrade_check_three_states() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    // 件③：父单 AC 含 re: 锚点但子单均未继承 → 父单系统评论提醒人工
    //（不阻塞发车）；子单已继承 / 父单无锚点 → 不评论。三态钉死。
    let dir = unique_dir("confirm-anchor-check");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let actor = nemesis_board::Actor::system("board");
    let mk_parent = |title: &str, ac: &str| {
        store
            .create_issue(nemesis_board::NewIssue {
                title: title.to_string(),
                acceptance_criteria: (!ac.is_empty()).then(|| ac.to_string()),
                creator: actor.clone(),
                ..nemesis_board::NewIssue::default()
            })
            .unwrap()
    };
    let sub = |title: &str, ac: &str| nemesis_board::PlannedSubIssue {
        title: title.to_string(),
        acceptance_criteria: ac.to_string(),
        ..nemesis_board::PlannedSubIssue::default()
    };
    let has_check_comment = |id: i64| -> bool {
        store
            .list_comments(id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("锚点下放检查"))
    };

    // ① 继承：父含 re: 锚点 + 一个子单继承 → 不提醒。
    let p1 = mk_parent("父甲", "整体可用\n[CHECK] re:全部交付");
    confirm_plan(
        &store,
        &[], // 集群未装配 → 候选池空，派发波诚实停车（不撞本断言关注点）
        &no_backend,
        &p1,
        vec![
            sub("子甲1", "普通标准"),
            sub("子甲2", "[CHECK] re:子项交付"),
        ],
        &actor,
        &[],
    )
    .unwrap();
    assert!(!has_check_comment(p1.id), "子单已继承不应提醒: {p1:?}");

    // ② 未继承：父含 re: 锚点 + 子单全无 re: → 评论提醒且不阻塞发车
    //（file: 锚点不算继承——核验对象不同）。
    let p2 = mk_parent("父乙", "整体可用\n[CHECK] re:全部交付");
    let out = confirm_plan(
        &store,
        &[],
        &no_backend,
        &p2,
        vec![
            sub("子乙1", "普通标准"),
            sub("子乙2", "[CHECK] file:docs/x.md exists"),
        ],
        &actor,
        &[],
    )
    .unwrap();
    assert_eq!(
        out["created"].as_array().unwrap().len(),
        2,
        "锚点检查绝不阻塞发车: {out}"
    );
    assert!(has_check_comment(p2.id), "子单未继承必须落提醒评论");

    // ③ 无锚点：父单 AC 无 re: 锚点 → 不评论。
    let p3 = mk_parent("父丙", "普通验收标准");
    confirm_plan(
        &store,
        &[],
        &no_backend,
        &p3,
        vec![sub("子丙1", "普通标准")],
        &actor,
        &[],
    )
    .unwrap();
    assert!(!has_check_comment(p3.id), "父单无锚点不应提醒");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_issue_status_transition_and_illegal() {
    let dir = unique_dir("status");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(&ctx, "issue.create", serde_json::json!({ "title": "流转" }))
        .await
        .unwrap()
        .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();

    // 合法：backlog → in_progress
    let out = dispatch(
        &ctx,
        "issue.status",
        serde_json::json!({ "id": id, "status": "in_progress" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issue"]["status"], "in_progress");
    // 转移写入 status_change 评论。
    assert!(
        out["issue"]["comments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["ctype"] == "status_change")
    );

    // 非法：in_progress → backlog
    let err = dispatch(
        &ctx,
        "issue.status",
        serde_json::json!({ "id": id, "status": "backlog" }),
    )
    .await
    .expect_err("illegal transition must be rejected");
    assert!(err.contains("非法状态转移"), "{err}");

    // 未知 status 字符串
    let err = dispatch(
        &ctx,
        "issue.status",
        serde_json::json!({ "id": id, "status": "bogus" }),
    )
    .await
    .expect_err("unknown status must be rejected");
    assert!(err.contains("未知 status"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_issue_assign_and_update() {
    let dir = unique_dir("assign-update");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(&ctx, "issue.create", serde_json::json!({ "title": "派活" }))
        .await
        .unwrap()
        .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();

    // assign（成对提供）
    let out = dispatch(
        &ctx,
        "issue.assign",
        serde_json::json!({ "id": id, "assignee_type": "worker", "assignee_id": "node-b" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issue"]["assignee"], "worker");
    assert_eq!(out["issue"]["assignee_id"], "node-b");

    // assign 只给一半 → 报错
    let err = dispatch(
        &ctx,
        "issue.assign",
        serde_json::json!({ "id": id, "assignee_type": "worker" }),
    )
    .await
    .expect_err("half assignee must be rejected");
    assert!(err.contains("成对"), "{err}");

    // update patch（priority + description）
    let out = dispatch(
        &ctx,
        "issue.update",
        serde_json::json!({ "id": id, "priority": priority::URGENT, "description": "新描述" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issue"]["priority"], priority::URGENT);
    assert_eq!(out["issue"]["description"], "新描述");

    // update 缺 id → 报错
    assert!(
        dispatch(&ctx, "issue.update", serde_json::json!({ "title": "x" }))
            .await
            .is_err()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// 嵌套 patch 形态 loud 拒绝（回归锁）：`{id, patch:{...}}` 此前
// 静默不生效还回 updated:true——三个 update 命令都必须报错而不是假成功。
#[tokio::test]
async fn test_update_commands_reject_nested_patch_form() {
    let dir = unique_dir("nested-patch-reject");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "形态守卫" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();

    let err = dispatch(
        &ctx,
        "issue.update",
        serde_json::json!({ "id": id, "patch": { "title": "嵌套" } }),
    )
    .await
    .expect_err("nested patch form must be rejected");
    assert!(err.contains("嵌套 patch"), "{err}");
    // 确认拒绝发生在写库前：title 未被改动。
    let out = dispatch(&ctx, "issue.get", serde_json::json!({ "id": id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issue"]["title"], "形态守卫");

    let err = dispatch(
        &ctx,
        "autopilot.update",
        serde_json::json!({ "id": 1, "patch": { "enabled": true } }),
    )
    .await
    .expect_err("autopilot.update nested form must be rejected");
    assert!(err.contains("嵌套 patch"), "{err}");

    let err = dispatch(
        &ctx,
        "project.update",
        serde_json::json!({ "id": 1, "patch": { "name": "x" } }),
    )
    .await
    .expect_err("project.update nested form must be rejected");
    assert!(err.contains("嵌套 patch"), "{err}");

    // 非对象的 patch 字段（null）不算嵌套形态，不误伤扁平更新。
    dispatch(
        &ctx,
        "issue.update",
        serde_json::json!({ "id": id, "description": "ok", "patch": null }),
    )
    .await
    .unwrap()
    .unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_comments_activity_subscribers() {
    let dir = unique_dir("social");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(&ctx, "issue.create", serde_json::json!({ "title": "讨论" }))
        .await
        .unwrap()
        .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();

    dispatch(
        &ctx,
        "comment.add",
        serde_json::json!({ "issue_id": id, "content": "第一条" }),
    )
    .await
    .expect("comment.add should succeed");
    // 空评论被拒（store 校验透传）。
    assert!(
        dispatch(
            &ctx,
            "comment.add",
            serde_json::json!({ "issue_id": id, "content": "  " })
        )
        .await
        .is_err()
    );

    let out = dispatch(&ctx, "comment.list", serde_json::json!({ "issue_id": id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["comments"].as_array().unwrap().len(), 1);

    let out = dispatch(&ctx, "activity.list", serde_json::json!({ "issue_id": id }))
        .await
        .unwrap()
        .unwrap();
    let acts = out["activity"].as_array().unwrap();
    assert!(acts.iter().any(|a| a["action"] == "created"));
    assert!(acts.iter().any(|a| a["action"] == "commented"));

    dispatch(
        &ctx,
        "subscriber.add",
        serde_json::json!({ "issue_id": id }),
    )
    .await
    .expect("subscriber.add should succeed");
    let out = dispatch(
        &ctx,
        "subscriber.list",
        serde_json::json!({ "issue_id": id }),
    )
    .await
    .unwrap()
    .unwrap();
    let subs = out["subscribers"].as_array().unwrap();
    // 创建者（admin/dashboard，固定身份）+ 手动订阅（同一 admin 身份 → 幂等一条）。
    assert!(subs.iter().any(|s| s["subscriber"]["kind"] == "admin"));
    dispatch(
        &ctx,
        "subscriber.remove",
        serde_json::json!({ "issue_id": id }),
    )
    .await
    .expect("subscriber.remove should succeed");
    let out = dispatch(
        &ctx,
        "subscriber.list",
        serde_json::json!({ "issue_id": id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(out["subscribers"].as_array().unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_projects_attachments_stats() {
    let dir = unique_dir("proj");
    let ctx = make_ctx_with_board(&dir);

    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "主项目", "icon": "🚀" }),
    )
    .await
    .unwrap()
    .unwrap();
    let pid = out["project"]["id"].as_i64().unwrap();
    // 重名拒绝。
    assert!(
        dispatch(
            &ctx,
            "project.create",
            serde_json::json!({ "name": "主项目" })
        )
        .await
        .is_err()
    );
    let out = dispatch(&ctx, "project.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["projects"].as_array().unwrap().len(), 1);

    // project 过滤 + stats + attachment。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "带项目", "project_id": pid }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();
    let out = dispatch(&ctx, "issue.list", serde_json::json!({ "project_id": pid }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 1);

    let out = dispatch(&ctx, "stats", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["by_status"]["backlog"], 1);

    // attachment.list 空（只读元数据）。
    let out = dispatch(
        &ctx,
        "attachment.list",
        serde_json::json!({ "issue_id": id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["attachments"].as_array().unwrap().len(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

/// 角色门控已移除（修复）：board.db 是节点本地数据（无集群同步、
/// CLI 同权直写），worker 对本机看板有完整写权——完整 CRUD 往返必须成功。
#[tokio::test]
async fn test_worker_role_has_full_write_access() {
    let dir = unique_dir("worker-write");
    let ctx = make_ctx_with_role(&dir, NodeRole::Worker);

    // worker 完整 CRUD 往返。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "worker 写入", "priority": 2 }),
    )
    .await
    .expect("worker must create issues locally");
    let issue = &out.unwrap()["issue"];
    assert_eq!(issue["number"], "NB-1");
    let id = issue["id"].as_i64().unwrap();

    let out = dispatch(
        &ctx,
        "issue.update",
        serde_json::json!({ "id": id, "priority": 3 }),
    )
    .await
    .expect("worker must update issues locally");
    assert_eq!(out.unwrap()["issue"]["priority"], 3);

    dispatch(
        &ctx,
        "comment.add",
        serde_json::json!({ "issue_id": id, "content": "来自 worker" }),
    )
    .await
    .expect("worker must add comments locally");

    let out = dispatch(
        &ctx,
        "issue.status",
        serde_json::json!({ "id": id, "status": "todo" }),
    )
    .await
    .expect("worker must transition status locally");
    assert_eq!(out.unwrap()["issue"]["status"], "todo");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 回归钉：曾经的 role 403 门控不得回归——18 个写命令在 worker 节点上允许
/// 进入参数校验阶段（有错也只能是业务校验错，绝不允许再出现 "403:" 语义）。
#[tokio::test]
async fn test_worker_role_never_403() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("worker-no-403");
    let ctx = make_ctx_with_role(&dir, NodeRole::Worker);

    for (cmd, data) in [
        ("issue.create", serde_json::json!({ "title": "x" })),
        ("issue.update", serde_json::json!({ "id": 1, "title": "x" })),
        ("issue.assign", serde_json::json!({ "id": 1 })),
        (
            "issue.status",
            serde_json::json!({ "id": 1, "status": "todo" }),
        ),
        (
            "issue.move",
            serde_json::json!({ "id": 1, "status": "todo", "position": 0 }),
        ),
        ("issue.dispatch", serde_json::json!({ "id": 1 })),
        ("issue.cancel", serde_json::json!({ "id": 1 })),
        (
            "comment.add",
            serde_json::json!({ "issue_id": 1, "content": "x" }),
        ),
        ("subscriber.add", serde_json::json!({ "issue_id": 1 })),
        ("subscriber.remove", serde_json::json!({ "issue_id": 1 })),
        ("project.create", serde_json::json!({ "name": "p" })),
        ("project.update", serde_json::json!({ "id": 1 })),
        (
            "attachment.add",
            serde_json::json!({ "issue_id": 1, "filename": "a.txt", "content": "eA==" }),
        ),
        ("inbox.mark_read", serde_json::json!({ "all": true })),
        (
            "autopilot.create",
            serde_json::json!({ "name": "ap", "title": "t", "cron": "0 9 * * *" }),
        ),
        ("autopilot.update", serde_json::json!({ "id": 1 })),
        ("autopilot.remove", serde_json::json!({ "id": 1 })),
        ("autopilot.run", serde_json::json!({ "id": 1 })),
    ] {
        if let Err(err) = dispatch(&ctx, cmd, data).await {
            assert!(
                !err.starts_with("403:"),
                "{cmd} must not be role-gated on worker: {err}"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// coordinator 写路径照常可用（role 现在只是元数据，不改变任何权限）。
#[tokio::test]
async fn test_coordinator_role_writes_allowed() {
    let dir = unique_dir("coordinator-gate");
    let ctx = make_ctx_with_role(&dir, NodeRole::Coordinator);
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "权威节点" }),
    )
    .await
    .expect("coordinator writes must pass the gate");
    assert_eq!(out.unwrap()["issue"]["number"], "NB-1");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 派发链路（无集群实例的校验矩阵）：本地校验先行（目标/状态/重复
/// 派发），集群缺失最后报——错误指向明确且校验不依赖集群实例。
/// （dispatch 走集群，无 cluster feature 时 handler 直接报缺依赖 → 测试随之门控。）
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_issue_dispatch_validation_without_cluster() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("dispatch-validation");
    let ctx = make_ctx_with_board(&dir);

    // 缺 id。
    let err = dispatch(&ctx, "issue.dispatch", serde_json::json!({}))
        .await
        .expect_err("missing id must error");
    assert!(err.contains("missing field: id"), "{err}");

    // 建 issue（无指派）→ 缺目标。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "派发目标校验" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();
    // 双档拍板：集群节点名接收者只允许集群档单据——本测试验证的是
    // 校验阶梯与集群缺失收尾，夹具显式改档（否则档位前置闸先出
    // 「档位冲突」，测试意图失真）。
    store_of(&ctx)
        .set_issue_execution(id, Some(ExecutionTier::Cluster), &Actor::admin("t"))
        .unwrap();
    let err = dispatch(&ctx, "issue.dispatch", serde_json::json!({ "id": id }))
        .await
        .expect_err("no target must error");
    assert!(err.contains("缺少派发目标"), "{err}");

    // manager_self 指派 → 明确拒绝远端派发。
    dispatch(
        &ctx,
        "issue.assign",
        serde_json::json!({ "id": id, "assignee_type": "manager_self", "assignee_id": "coord-1" }),
    )
    .await
    .unwrap();
    let err = dispatch(&ctx, "issue.dispatch", serde_json::json!({ "id": id }))
        .await
        .expect_err("manager_self must be rejected");
    assert!(err.contains("manager_self"), "{err}");

    // 显式 target 覆盖指派 → 校验全过后，集群缺失收尾。
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": id, "target": "node-b" }),
    )
    .await
    .expect_err("missing cluster must error last");
    assert!(err.contains("集群未运行"), "{err}");

    // 终态（done）→ 不可派发。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "终态派发" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id2 = out["issue"]["id"].as_i64().unwrap();
    store_of(&ctx)
        .set_issue_execution(id2, Some(ExecutionTier::Cluster), &Actor::admin("t"))
        .unwrap();
    dispatch(
        &ctx,
        "issue.status",
        serde_json::json!({ "id": id2, "status": "done" }),
    )
    .await
    .unwrap();
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": id2, "target": "node-b" }),
    )
    .await
    .expect_err("terminal issue must be rejected");
    assert!(err.contains("不可派发"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// F-（真机实证）：急停发车护栏——estop ENGAGED 时手动
/// 发车面（issue.dispatch / issue.plan / autopilot.run / project.create
/// auto_start）一律诚实拒绝；release 后放行到既有校验链（此处无集群，
/// 落到「集群未运行」即证明护栏已过）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_estop_blocks_dispatch_family_entries() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("estop-dispatch-gate");
    let ctx = make_ctx_with_board(&dir);

    // 建 issue（建单不是发车面，急停中放行）。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "急停护栏" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();
    // 双档拍板：释放后验证「护栏放行 → 集群缺失收尾」，接收者 node-b
    // 需集群档单据（否则档位前置闸先出「档位冲突」）。
    store_of(&ctx)
        .set_issue_execution(id, Some(ExecutionTier::Cluster), &Actor::admin("t"))
        .unwrap();

    // 挂急停（ctx.state.estop 置为 ENGAGED 态——AppState: Clone 字段换新）。
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    assert!(estop.is_engaged());
    let mut estopped = (*ctx.state).clone();
    estopped.estop = Some(estop);
    let ctx_e = RequestContext {
        session_id: ctx.session_id.clone(),
        chat_id: ctx.chat_id.clone(),
        workspace: ctx.workspace.clone(),
        home: ctx.home.clone(),
        state: Arc::new(estopped),
        auth_method: ctx.auth_method.clone(),
    };

    // issue.dispatch → 拒（护栏先于一切校验，连 data 都不解析）。
    let err = dispatch(&ctx_e, "issue.dispatch", serde_json::json!({}))
        .await
        .expect_err("estop must refuse dispatch");
    assert!(err.contains("急停（E-STOP）"), "{err}");

    // issue.plan → 拒。
    let err = dispatch(&ctx_e, "issue.plan", serde_json::json!({}))
        .await
        .expect_err("estop must refuse plan");
    assert!(err.contains("急停（E-STOP）"), "{err}");

    // autopilot.run → 拒（护栏在 id 解析前）。
    let err = dispatch(&ctx_e, "autopilot.run", serde_json::json!({}))
        .await
        .expect_err("estop must refuse autopilot run");
    assert!(err.contains("急停（E-STOP）"), "{err}");

    // project.create + auto_start → 项目照建（非发车面），auto_start 拒。
    let out = dispatch(
        &ctx_e,
        "project.create",
        serde_json::json!({ "name": "急停项目", "auto_start": true }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["created"], true, "project itself must still be created");
    let err = out["auto_start"]["error"].as_str().unwrap_or("");
    assert!(
        err.contains("急停（E-STOP）"),
        "auto_start must be refused: {out}"
    );

    // 释放 → 同一批入口放行到既有校验链（无集群 → 「集群未运行」/
    // missing field，均证明已过护栏）。
    ctx_e.state.estop.as_ref().unwrap().release();
    let err = dispatch(
        &ctx_e,
        "issue.dispatch",
        serde_json::json!({ "id": id, "target": "node-b" }),
    )
    .await
    .expect_err("after release must fall through to cluster check");
    assert!(err.contains("集群未运行"), "{err}");

    let err = dispatch(&ctx_e, "issue.plan", serde_json::json!({}))
        .await
        .expect_err("after release plan must reach its own validation");
    assert!(err.contains("missing field: id"), "{err}");

    let err = dispatch(&ctx_e, "autopilot.run", serde_json::json!({}))
        .await
        .expect_err("after release autopilot.run must reach id validation");
    assert!(err.contains("missing field: id"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG 共享本地执行器 stub：执行面注册表是进程级共享全局——本测试
/// 二进制内的 self 分臂测试共用同一 Arc，各自持注册表串行锁 +
/// PLAN_TEST_LOCK + delta 计数，互不踩计数。stub 只在 target="self"
/// 分臂被调（集群路径不受影响）。
#[cfg(feature = "cluster")]
struct RecordingLocalExecutor(std::sync::Mutex<Vec<(String, i64)>>);

#[cfg(feature = "cluster")]
impl crate::handlers::board::ExecutionBackend for RecordingLocalExecutor {
    fn id(&self) -> &str {
        "local"
    }

    fn declares(&self) -> Vec<crate::handlers::board::BackendCandidate> {
        vec![]
    }

    fn can_run(&self, req: &crate::handlers::board::DispatchRequest) -> Result<bool, String> {
        Ok(req.target.eq_ignore_ascii_case("self"))
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        None
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        true
    }

    fn begin(&self, _req: &crate::handlers::board::DispatchRequest) -> Result<String, String> {
        Ok(format!("local-{}", uuid::Uuid::new_v4()))
    }

    fn submit(
        &self,
        task_id: &str,
        req: crate::handlers::board::DispatchRequest,
    ) -> Result<crate::handlers::board::BackendAdmission, String> {
        self.0
            .lock()
            .unwrap()
            .push((task_id.to_string(), req.issue_id));
        Ok(crate::handlers::board::BackendAdmission {
            canonical_worker: "self".into(),
            baseline_commit: None,
        })
    }

    fn cancel(&self, _task_id: &str, _reason: &str) -> Result<bool, String> {
        Ok(false)
    }

    fn status(&self) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(feature = "cluster")]
fn shared_local_executor() -> std::sync::Arc<RecordingLocalExecutor> {
    static SHARED: std::sync::OnceLock<std::sync::Arc<RecordingLocalExecutor>> =
        std::sync::OnceLock::new();
    let exec = SHARED
        .get_or_init(|| std::sync::Arc::new(RecordingLocalExecutor(Default::default())))
        .clone();
    // 每次调用都重注册（upsert-by-id 幂等）：注册表是进程级共享全局，
    // 其他测试（execution_backend/tests.rs 注册表清场）会把本注册摘掉——
    // OnceLock 只在首调注册的话，后续 get_or_init 命中缓存却不重新注册，
    // 派发测试全部撞「本地执行器未装配」（幽灵缓存）。重注册 = 注册表
    // 自愈，O(1) 原位替换。
    crate::handlers::board::register_execution_backend(
        exec.clone() as std::sync::Arc<dyn crate::handlers::board::ExecutionBackend>
    );
    exec
}

/// BUG 回归锁（手动派发缺 self 分臂）：WSAPI issue.dispatch 带
/// target="self" 必须走本地执行面 dispatch_issue_local，不得直落集群单臂
/// 旧行为在空集群注册表（cluster=None）下报「集群未运行」（装配集群
/// 时报「未知节点：self」），手动本地发车全断。修复形态 = self 委托下沉
/// dispatch_issue_core 入口单点（全部调用方生效）；本测试经 WSAPI 入口
/// 钉端到端行为。负对照臂：target="node-b" 仍走集群臂（空注册表报
/// 「集群未运行」），防过修（self 分支不得吞掉集群目标）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_issue_dispatch_self_targets_local_executor() {
    // 注册表是进程级共享全局（B1.2）：与注册表清场测试互斥全程持有；
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();

    let submits = shared_local_executor();
    let dir = unique_dir("dispatch-self-local");
    // make_ctx_with_board 的 AppState.cluster = None——旧行为（走 core）
    // 在此必报「集群未运行」，与「本地执行器被调」互斥，定性零歧义。
    let ctx = make_ctx_with_board(&dir);

    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "手动本地发车" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();
    let baseline = { submits.0.lock().unwrap().len() };

    // 新行为：target="self" → 本地执行器直驱（不走集群查表）。
    let out = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": id, "target": "self" }),
    )
    .await
    .expect("target=self must dispatch via local executor");
    let out = out.unwrap();
    assert_eq!(out["dispatched"], true, "self dispatch must succeed: {out}");
    let task_id = out["task_id"].as_str().unwrap();
    assert!(
        task_id.starts_with("local-"),
        "task id must carry local- prefix: {task_id}"
    );

    // 块作用域持锁断言（词法上先于后续 await 结束，过 await_holding_lock）。
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(
            calls.len() - baseline,
            1,
            "executor must be called exactly once"
        );
        assert_eq!(
            calls.last().unwrap().1,
            id,
            "local dispatch must target this issue"
        );
    }

    // 派发行存续（等执行器写回终态）→ in_progress 推进照常（镜像集群发车）。
    assert_eq!(
        store_of(&ctx).get_issue(id).unwrap().status,
        nemesis_board::IssueStatus::InProgress,
    );

    // 负对照：另一单 target="node-b" 仍走集群臂（无集群 → 「集群未运行」），
    // self 分支不得吞掉集群目标。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "集群目标不吞" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id2 = out["issue"]["id"].as_i64().unwrap();
    // 双档拍板：负对照要验证「集群节点名不吞进 self 本地臂」——单据须
    // 集群档（本地档下 node-b 会先撞档位前置闸，到不了集群臂）。
    store_of(&ctx)
        .set_issue_execution(id2, Some(ExecutionTier::Cluster), &Actor::admin("t"))
        .unwrap();
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": id2, "target": "node-b" }),
    )
    .await
    .expect_err("cluster target must still hit cluster arm");
    assert!(err.contains("集群未运行"), "{err}");
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(
            calls.len(),
            baseline + 1,
            "cluster-target dispatch must not consult the local executor"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG 回归锁（core 层单点下沉）：dispatch_issue_core 对
/// target="self" 恒委托本地执行面（含 cluster=None）——WSAPI 手动派发 /
/// conflict resume 重派 / 送达失败 sweep 重试 / auto_dispatch（本地单
/// assignee_id="self"）/ autopilot / plan 依赖波全部调用方一处语义生效。
/// 旧行为 cluster=None 时在集群检查报「集群未运行」。负对照：非 self
/// 目标照旧落集群臂且执行器零调用。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_dispatch_issue_core_self_delegates_to_local_executor() {
    // 注册表是进程级共享全局（B1.2）：与注册表清场测试互斥全程持有。
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();

    let submits = shared_local_executor();
    let dir = unique_dir("core-self-delegate");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "core self 委托单".into(),
            ..Default::default()
        })
        .unwrap();
    let baseline = { submits.0.lock().unwrap().len() };

    let out = super::dispatch_issue_core(&store, None, issue.id, "self", &Actor::admin("t"), None)
        .expect("cluster=None + target=self must delegate to local executor");
    assert_eq!(out["dispatched"], true, "self dispatch must succeed: {out}");
    assert!(
        out["task_id"].as_str().unwrap().starts_with("local-"),
        "delegated dispatch must carry local- task id"
    );

    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(
            calls.len() - baseline,
            1,
            "executor must be called exactly once"
        );
        assert_eq!(calls.last().unwrap().1, issue.id);
    }
    assert_eq!(
        store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress,
        "delegated dispatch must advance in_progress"
    );

    // 负对照：非 self 目标照旧落集群臂（None → 「集群未运行」），执行器
    // 零调用。单据显式集群档——本地档下 node-b 先撞档位前置闸，到不了
    // 集群臂（双档拍板语义）。
    let issue2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "core 集群目标单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(issue2.id, Some(ExecutionTier::Cluster), &Actor::admin("t"))
        .unwrap();
    let err =
        super::dispatch_issue_core(&store, None, issue2.id, "node-b", &Actor::admin("t"), None)
            .unwrap_err();
    assert!(err.contains("集群未运行"), "{err}");
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(
            calls.len(),
            baseline + 1,
            "cluster target must not consult the local executor"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_board_not_injected_and_unknown_cmd() {
    let dir = unique_dir("noinject");
    let ctx = make_ctx_with_board(&dir);
    // 摘掉 board 注入 → 统一报 "board service not available"。
    let mut ctx2 = RequestContext {
        session_id: ctx.session_id.clone(),
        chat_id: ctx.chat_id.clone(),
        workspace: ctx.workspace.clone(),
        home: ctx.home.clone(),
        state: ctx.state.clone(),
        auth_method: crate::session::AuthMethod::default(),
    };
    // 复制 state 后替换 board 字段：直接构造一个 board=None 的 AppState 克隆。
    ctx2.state = {
        let mut s = (*ctx.state).clone();
        s.board = None;
        Arc::new(s)
    };
    let err = BoardHandler
        .handle_cmd("issue.list", Some(serde_json::json!({})), &ctx2)
        .await
        .expect_err("missing board must error");
    assert_eq!(err, "board service not available");

    // 未知命令。
    let err = BoardHandler
        .handle_cmd("bogus", Some(serde_json::json!({})), &ctx)
        .await
        .expect_err("unknown command must error");
    assert!(err.contains("unknown command: board.bogus"), "{err}");

    // 缺 workspace。
    let mut ctx3 = RequestContext {
        session_id: ctx.session_id.clone(),
        chat_id: ctx.chat_id.clone(),
        workspace: None,
        home: ctx.home.clone(),
        state: ctx.state.clone(),
        auth_method: crate::session::AuthMethod::default(),
    };
    ctx3.state = ctx.state.clone();
    let err = BoardHandler
        .handle_cmd("issue.list", Some(serde_json::json!({})), &ctx3)
        .await
        .expect_err("missing workspace must error");
    assert_eq!(err, "workspace not configured");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 看板拖拽：同列重排只改 position（无 status_change 评论，产生
/// reordered 活动）；跨列走状态机（status_change 评论）；非法转移与缺参拒绝。
#[tokio::test]
async fn test_issue_move_handler() {
    let dir = unique_dir("move");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(&ctx, "issue.create", serde_json::json!({ "title": "拖拽" }))
        .await
        .unwrap()
        .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();

    // 同列重排：只改 position，不产生 status_change 评论。
    let out = dispatch(
        &ctx,
        "issue.move",
        serde_json::json!({ "id": id, "status": "backlog", "position": 42 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["moved"], true);
    assert_eq!(out["issue"]["status"], "backlog");
    assert_eq!(out["issue"]["position"], 42);
    assert!(
        out["issue"]["comments"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["ctype"] != "status_change")
    );
    let out = dispatch(&ctx, "activity.list", serde_json::json!({ "issue_id": id }))
        .await
        .unwrap()
        .unwrap();
    assert!(
        out["activity"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["action"] == "reordered")
    );

    // 跨列：backlog → in_progress + 指定 position（一个原子操作）。
    let out = dispatch(
        &ctx,
        "issue.move",
        serde_json::json!({ "id": id, "status": "in_progress", "position": 7 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issue"]["status"], "in_progress");
    assert_eq!(out["issue"]["position"], 7);
    assert!(
        out["issue"]["comments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["ctype"] == "status_change")
    );

    // 非法转移（in_progress → backlog）被状态机拒绝。
    let err = dispatch(
        &ctx,
        "issue.move",
        serde_json::json!({ "id": id, "status": "backlog", "position": 0 }),
    )
    .await
    .expect_err("illegal move must be rejected");
    assert!(err.contains("非法状态转移"), "{err}");

    // 缺 position。
    let err = dispatch(
        &ctx,
        "issue.move",
        serde_json::json!({ "id": id, "status": "todo" }),
    )
    .await
    .expect_err("missing position must error");
    assert!(err.contains("missing field: position"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 附件上传/下载：base64 内容落盘 workspace/board/files/issue_N/，
/// storage_path 记 workspace 相对路径；坏 base64 / 穿越文件名 / 缺 issue 拒绝。
#[tokio::test]
async fn test_attachment_add_get_roundtrip() {
    let dir = unique_dir("attachment");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "带附件" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();

    // 上传 "hello"（base64）→ 落盘 + 元数据入表。
    let out = dispatch(
        &ctx,
        "attachment.add",
        serde_json::json!({ "issue_id": id, "filename": "note.txt", "content": "aGVsbG8=" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["added"], true);
    assert_eq!(out["attachment"]["filename"], "note.txt");
    assert_eq!(out["attachment"]["size"], 5);
    let att_id = out["attachment"]["id"].as_i64().unwrap();
    let storage_path = out["attachment"]["storage_path"].as_str().unwrap();
    assert!(
        storage_path.starts_with("board/files/issue_"),
        "{storage_path}"
    );
    let files_dir = dir.join("board").join("files").join(format!("issue_{id}"));
    assert_eq!(
        std::fs::read_dir(&files_dir).unwrap().count(),
        1,
        "exactly one stored file"
    );

    // 下载回读 → base64 解码回原文。
    let out = dispatch(&ctx, "attachment.get", serde_json::json!({ "id": att_id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["content"], "aGVsbG8=");
    assert_eq!(out["attachment"]["id"], att_id);

    // attachment.list 元数据可见。
    let out = dispatch(
        &ctx,
        "attachment.list",
        serde_json::json!({ "issue_id": id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["attachments"].as_array().unwrap().len(), 1);

    // 坏 base64 拒绝。
    let err = dispatch(
        &ctx,
        "attachment.add",
        serde_json::json!({ "issue_id": id, "filename": "x.txt", "content": "!!!" }),
    )
    .await
    .expect_err("bad base64 must be rejected");
    assert!(err.contains("base64"), "{err}");

    // `..` 文件名拒绝（穿越段会被消毒取基本名，`..` 本体无基本名）。
    let err = dispatch(
        &ctx,
        "attachment.add",
        serde_json::json!({ "issue_id": id, "filename": "..", "content": "aGVsbG8=" }),
    )
    .await
    .expect_err("dotdot filename must be rejected");
    assert!(err.contains("非法附件文件名"), "{err}");

    // 不存在的 issue 拒绝（先校验后落盘 → 不产生新文件）。
    assert!(
        dispatch(
            &ctx,
            "attachment.add",
            serde_json::json!({ "issue_id": 99999, "filename": "x.txt", "content": "aGVsbG8=" }),
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read_dir(&files_dir).unwrap().count(),
        1,
        "no file for missing issue"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 项目字段级更新：patch 语义（未提供字段保持原值）、空名拒绝、
/// 缺 id / 不存在的项目拒绝。
#[tokio::test]
async fn test_project_update_handler() {
    let dir = unique_dir("project-update");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "旧名", "description": "旧描述" }),
    )
    .await
    .unwrap()
    .unwrap();
    let pid = out["project"]["id"].as_i64().unwrap();

    // 字段级 patch：改名 + 归档（未提供的 description 保持原值）。
    let out = dispatch(
        &ctx,
        "project.update",
        serde_json::json!({ "id": pid, "name": "新名", "status": "archived" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);
    assert_eq!(out["project"]["name"], "新名");
    assert_eq!(out["project"]["status"], "archived");
    assert_eq!(out["project"]["description"], "旧描述");

    // 空名拒绝。
    let err = dispatch(
        &ctx,
        "project.update",
        serde_json::json!({ "id": pid, "name": "  " }),
    )
    .await
    .expect_err("empty name must be rejected");
    assert!(err.contains("must not be empty"), "{err}");

    // 缺 id。
    assert!(
        dispatch(&ctx, "project.update", serde_json::json!({ "name": "x" }))
            .await
            .is_err()
    );

    // 不存在的项目。
    let err = dispatch(
        &ctx,
        "project.update",
        serde_json::json!({ "id": 99999, "name": "x" }),
    )
    .await
    .expect_err("missing project must error");
    assert!(err.contains("not found"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 归档项目删除（project.remove）：活项目 loud 拒绝；archived 放行并
/// 级联清从属数据（响应带逐表统计）；删除后项目从列表消失、同名可再建。
#[tokio::test]
async fn test_project_remove_archived_only_with_cascade() {
    let dir = unique_dir("project-remove");
    let ctx = make_ctx_with_board(&dir);

    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "待删项目", "description": "" }),
    )
    .await
    .unwrap()
    .unwrap();
    let pid = out["project"]["id"].as_i64().unwrap();

    // 挂从属数据：一个项目内 issue + 一条评论。
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let mut ni = nemesis_board::NewIssue {
        title: "子单".into(),
        ..Default::default()
    };
    ni.project_id = Some(pid);
    let issue = store.create_issue(ni).unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::admin("admin"),
            content: "评论一条".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();

    // 活项目删除 loud 拒绝（报错带当前状态）。
    let err = dispatch(
        &ctx,
        "project.remove",
        serde_json::json!({ "project_id": pid }),
    )
    .await
    .expect_err("active project must be rejected");
    assert!(err.contains("仅已归档") && err.contains("active"), "{err}");

    // 归档 → 删除，响应带逐表统计。
    dispatch(
        &ctx,
        "project.update",
        serde_json::json!({ "id": pid, "status": "archived" }),
    )
    .await
    .unwrap()
    .unwrap();
    let out = dispatch(
        &ctx,
        "project.remove",
        serde_json::json!({ "project_id": pid }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["removed"], true);
    assert_eq!(out["stats"]["project_id"], pid);
    assert_eq!(out["stats"]["project_name"], "待删项目");
    assert_eq!(out["stats"]["issues"], 1);
    assert_eq!(out["stats"]["comments"], 1);

    // 列表不再出现；issue 也随级联消失。
    let out = dispatch(&ctx, "project.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let rows = out["projects"].as_array().unwrap();
    assert!(
        rows.iter().all(|p| p["id"].as_i64() != Some(pid)),
        "删除后列表不应再有该项目"
    );
    let out = dispatch(&ctx, "issue.list", serde_json::json!({ "project_id": pid }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issues"].as_array().unwrap().len(), 0);

    // 同名可再建（项目名占用已释放）。
    dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "待删项目" }),
    )
    .await
    .expect("同名项目删除后应可再建");

    // 缺 project_id。
    assert!(
        dispatch(&ctx, "project.remove", serde_json::json!({}))
            .await
            .is_err()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 收件箱：store 事件钩子产生通知（测试经 store 直播种子，handler
/// 评论作者=创建者会被排除）；admin wildcard 全量可见；单条/全部已读幂等。
#[tokio::test]
async fn test_inbox_list_and_mark_read() {
    let dir = unique_dir("inbox");
    let ctx = make_ctx_with_board(&dir);

    // 直接经 store 播种两条 admin 通知（comment.add 的作者即创建者本人，
    // 通知会把作者排除，不适合造数）。
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    for title in ["通知一", "通知二"] {
        store
            .notify(nemesis_board::NewNotification {
                recipient: nemesis_board::Actor::admin("admin"),
                kind: nemesis_board::notification_kind::COMMENTED.to_string(),
                title: title.to_string(),
                content: "正文".to_string(),
                issue_id: None,
            })
            .expect("seed notification");
    }

    // inbox.list → admin wildcard（recipient_id=None）收全量，最新在前。
    let out = dispatch(&ctx, "inbox.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["unread"], 2);
    let list = out["notifications"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["title"], "通知二");

    // unread_only + limit 过滤。
    let out = dispatch(
        &ctx,
        "inbox.list",
        serde_json::json!({ "unread_only": true, "limit": 1 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["notifications"].as_array().unwrap().len(), 1);

    // 单条已读（幂等：第二次 marked=0）。
    let first_id = list[0]["id"].as_i64().unwrap();
    let out = dispatch(
        &ctx,
        "inbox.mark_read",
        serde_json::json!({ "id": first_id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["marked"], 1);
    assert_eq!(out["unread"], 1);
    let out = dispatch(
        &ctx,
        "inbox.mark_read",
        serde_json::json!({ "id": first_id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["marked"], 0);
    assert_eq!(out["unread"], 1);

    // 全部已读。
    let out = dispatch(&ctx, "inbox.mark_read", serde_json::json!({ "all": true }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["marked"], 1);
    assert_eq!(out["unread"], 0);
    let out = dispatch(
        &ctx,
        "inbox.list",
        serde_json::json!({ "unread_only": true }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["notifications"].as_array().unwrap().len(), 0);

    // 缺 id 且无 all → 报错。
    assert!(
        dispatch(&ctx, "inbox.mark_read", serde_json::json!({}))
            .await
            .is_err()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// issue.cancel 校验矩阵（无集群实例，修订后的契约）：无派发
/// 直接终态（停车场单/依赖闸未放行单不需要集群）；有在途派发时集群缺失
/// 在动账前拒（取消 = 下行 task_cancel，竞态守卫在集群校验之后才动账）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_issue_cancel_validation_without_cluster() {
    let dir = unique_dir("cancel-validation");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();

    // 建 issue → 无派发 → 直接终态（不再要求集群参与）。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "待取消" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();
    let out = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["cancelled"], true, "无派发单必须可直接取消");
    assert!(out["task_id"].is_null(), "无派发取消不得编造 task_id");
    assert_eq!(out["issue"]["status"], "cancelled");

    // 已终态单再取消：幂等（状态机原地不动，联动早退）。
    let out = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issue"]["status"], "cancelled");

    // 直播一条 dispatched 派发（绕过集群）→ 有在途派发时集群必需。
    let other = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "在途取消" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id2 = other["issue"]["id"].as_i64().unwrap();
    let actor = nemesis_board::Actor::admin("test-session");
    store
        .insert_dispatch("task-cancel-1", id2, "node-b", &actor)
        .expect("seed dispatch");
    let err = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": id2 }))
        .await
        .expect_err("missing cluster must error");
    assert!(err.contains("集群未运行"), "{err}");

    // 未动账：派发仍在、issue 状态未变。
    assert!(store.get_active_dispatch(id2).unwrap().is_some());
    let out = dispatch(&ctx, "issue.get", serde_json::json!({ "id": id2 }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issue"]["status"], "backlog");

    let _ = std::fs::remove_dir_all(&dir);
}

/// issue.cancel_dispatch（只撤派发、单据存活）：无在途派发诚实报错；
/// 有在途派发、集群缺失 = 本地撤回 + 下行退化 warn（撤回比 issue.cancel
/// 轻、可逆——重派即可，无需集群在动账前把关）；撤后 issue 状态不动、
/// 活动派发清零（重派闸放行）、再撤诚实报错、留痕评论在场。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_issue_cancel_dispatch_keeps_issue_alive() {
    let dir = unique_dir("cancel-dispatch");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();

    // 无在途派发 → 诚实报错。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "撤派发" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();
    let err = dispatch(
        &ctx,
        "issue.cancel_dispatch",
        serde_json::json!({ "id": id }),
    )
    .await
    .expect_err("no active dispatch must error");
    assert!(err.contains("无在途派发"), "{err}");

    // 直播一条 dispatched 派发（绕过集群）→ 撤回成功（集群缺失 = 仅本地
    // 撤回，下行 warn 不炸本体）。
    let actor = nemesis_board::Actor::admin("test-session");
    store
        .insert_dispatch("task-cd-1", id, "node-b", &actor)
        .expect("seed dispatch");
    let out = dispatch(
        &ctx,
        "issue.cancel_dispatch",
        serde_json::json!({ "id": id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["cancelled_dispatch"], true, "撤回应答必须立旗");
    assert_eq!(out["task_id"], "task-cd-1");

    // issue 状态不动（可直接重派）+ 活动派发清零（重派闸放行）。
    let out = dispatch(&ctx, "issue.get", serde_json::json!({ "id": id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issue"]["status"], "backlog", "撤派发不得动 issue 状态");
    assert!(
        !store.has_active_dispatch(id).unwrap(),
        "撤后重派闸必须放行"
    );

    // 派发行已终态：再撤 = 诚实报错（active 查不到 → 无在途派发文案）。
    let err = dispatch(
        &ctx,
        "issue.cancel_dispatch",
        serde_json::json!({ "id": id }),
    )
    .await
    .expect_err("terminal dispatch must error");
    assert!(err.contains("无在途派发"), "{err}");

    // 留痕评论在场（撤回不改状态，评论是重派线索的唯一载体）。
    let comments = store.list_comments(id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("派发已撤回")),
        "撤回必须留痕"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// autopilot：CRUD + 手动触发（target 空 → 仅建单，`{date}` 替换，
/// origin=autopilot 进 run 历史）+ target 非空但集群缺失 → 建单前拒绝 +
/// remove。cron 未注入（AppState.cron=None）→ 跳过 job 登记，cron_job_id
/// 保持 None（gateway 启动同步兜底）。
#[tokio::test]
async fn test_autopilot_crud_manual_run_and_history() {
    let dir = unique_dir("autopilot");
    let ctx = make_ctx_with_board(&dir);

    // create：坏 cron 先拒。
    let err = dispatch(
        &ctx,
        "autopilot.create",
        serde_json::json!({ "name": "坏", "title": "t", "cron": "not-a-cron" }),
    )
    .await
    .expect_err("bad cron must be rejected");
    assert!(err.contains("invalid cron"), "{err}");

    // create（target 空）→ cron 未注入也能建，cron_job_id 为 null。
    let out = dispatch(
        &ctx,
        "autopilot.create",
        serde_json::json!({
            "name": "每日报表", "title": "日报 {date}", "cron": "0 9 * * *", "target": ""
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["created"], true);
    let ap = out["autopilot"].clone();
    let ap_id = ap["id"].as_i64().unwrap();
    assert_eq!(ap["enabled"], true);
    assert!(ap["cron_job_id"].is_null());
    assert_eq!(ap["title"], "日报 {date}");

    // create（target 非空，用于派发拒绝分支）。
    let out = dispatch(
        &ctx,
        "autopilot.create",
        serde_json::json!({
            "name": "派活", "title": "任务 {date}", "cron": "0 10 * * *", "target": "node-b"
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let ap_dispatch_id = out["autopilot"]["id"].as_i64().unwrap();

    // list。
    let out = dispatch(&ctx, "autopilot.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["autopilots"].as_array().unwrap().len(), 2);

    // update：patch 语义（只改 enabled，其余不动）+ 坏 cron 拒绝。
    let out = dispatch(
        &ctx,
        "autopilot.update",
        serde_json::json!({ "id": ap_id, "enabled": false }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);
    assert_eq!(out["autopilot"]["enabled"], false);
    assert_eq!(out["autopilot"]["title"], "日报 {date}");
    assert!(
        dispatch(
            &ctx,
            "autopilot.update",
            serde_json::json!({ "id": ap_id, "cron": "bad" })
        )
        .await
        .is_err()
    );

    // 手动 run（target 空、enabled=false 也可手动触发）：仅建单 + {date} 替换。
    let out = dispatch(&ctx, "autopilot.run", serde_json::json!({ "id": ap_id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["ran"], true);
    assert!(out["dispatch"].is_null());
    let number = out["issue_number"].as_str().unwrap().to_string();
    assert!(
        !number.contains("{date}"),
        "placeholder must be substituted: {number}"
    );

    // target 非空 + 集群缺失 → 建单前拒绝（不留半成品）。④-g 统一编排：
    // 拒绝文案两编译形态同文「集群未运行」（backend_of 恒 None 判定，
    // 不再按 feature 分叉文案）。
    let err = dispatch(
        &ctx,
        "autopilot.run",
        serde_json::json!({ "id": ap_dispatch_id }),
    )
    .await
    .expect_err("dispatch target without cluster must error");
    assert!(err.contains("集群未运行"), "{err}");

    // run 历史：origin=autopilot 的 issue（只有 target 空的那次）。
    let out = dispatch(&ctx, "autopilot.runs", serde_json::json!({ "id": ap_id }))
        .await
        .unwrap()
        .unwrap();
    let issues = out["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["origin"]["origin_type"], "autopilot");
    assert_eq!(issues[0]["origin"]["origin_id"], ap_id.to_string());
    // last_run_at 已落账。
    let out = dispatch(&ctx, "autopilot.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let aps = out["autopilots"].as_array().unwrap();
    let ap_view = aps.iter().find(|a| a["id"] == ap_id).unwrap();
    assert!(!ap_view["last_run_at"].is_null());

    // remove → 再 run 报 not found。
    let out = dispatch(&ctx, "autopilot.remove", serde_json::json!({ "id": ap_id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["removed"], true);
    assert!(
        dispatch(&ctx, "autopilot.run", serde_json::json!({ "id": ap_id }))
            .await
            .is_err()
    );

    // 缺 id。
    assert!(
        dispatch(
            &ctx,
            "autopilot.update",
            serde_json::json!({ "enabled": true })
        )
        .await
        .is_err()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// .5 自动派发接口（board.auto_dispatch，默认关）

#[test]
fn auto_dispatch_gate_requires_switch_and_worker() {
    // 无 board 段（load_live None 的判定输入等价）→ 恒关。
    assert!(!should_auto_dispatch(None, Some(AssignmentType::Worker)));
    // 有段但开关关（Default）→ 关。
    let off = nemesis_config::BoardFlagConfig::default();
    assert!(!off.auto_dispatch);
    assert!(!should_auto_dispatch(
        Some(&off),
        Some(AssignmentType::Worker)
    ));
    // 开关开 + worker 指派 → 触发。
    let on = nemesis_config::BoardFlagConfig {
        auto_dispatch: true,
        ..Default::default()
    };
    assert!(should_auto_dispatch(
        Some(&on),
        Some(AssignmentType::Worker)
    ));
    // 开关开但非 worker（manager_self / 未指派）→ 不触发。
    assert!(!should_auto_dispatch(
        Some(&on),
        Some(AssignmentType::ManagerSelf)
    ));
    assert!(!should_auto_dispatch(Some(&on), None));
}

#[tokio::test]
async fn assign_worker_default_stays_pending_no_dispatch() {
    // 默认（无全局 config store → live_board_config None）：指派给 worker
    // 只写 assignee 元数据，不触发派发——行为与.5 之前完全一致
    //（不要求集群、状态不推进、无 ⛔ 评论）。
    let dir = unique_dir("assign-default-off");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "默认关" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();

    let out = dispatch(
        &ctx,
        "issue.assign",
        serde_json::json!({ "id": id, "assignee_type": "worker", "assignee_id": "node-b" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["assigned"], true);
    assert_eq!(out["issue"]["assignee"], "worker");
    assert_eq!(out["issue"]["status"], "backlog");

    // 无系统评论（⛔ 自动派发失败等）产生。
    let out = dispatch(&ctx, "comment.list", serde_json::json!({ "issue_id": id }))
        .await
        .unwrap()
        .unwrap();
    assert!(out["comments"].as_array().unwrap().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn auto_dispatch_on_without_cluster_leaves_trace_comment() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    // 开关开 + 无集群：内核函数直接调用（config 显式入参，不碰进程级全局
    // config store——OnceLock 不可清除，全局态操作是并行 flake 源）。断言
    // ① 返回 false（未派发）② ⛔ 系统评论留痕（「配置生效但能力缺失」
    // 可观测，与 issue.assign handler 内的调用同语义）。
    let dir = unique_dir("auto-on-nocluster");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let actor = nemesis_board::Actor::admin("test-session");

    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "开关开无集群".into(),
            ..Default::default()
        })
        .unwrap();
    let issue = store
        .assign_issue(
            issue.id,
            Some(AssignmentType::Worker),
            Some("node-b".to_string()),
            &actor,
        )
        .unwrap();

    // 开关开 + 无集群 → 派发失败留痕，返回 false。
    let on = nemesis_config::BoardFlagConfig {
        auto_dispatch: true,
        ..Default::default()
    };
    let dispatched =
        super::auto_dispatch_with_config(Some(&on), &store, &no_backend, &issue, &actor);
    assert!(!dispatched, "no cluster → dispatch must not succeed");

    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| {
            matches!(c.ctype, nemesis_board::CommentType::System)
                && c.content.contains("自动派发失败")
        }),
        "expected auto-dispatch failure trace comment, got {comments:?}"
    );

    // 开关关（默认）→ 同一调用零评论零派发（gate 短路，无副作用）。
    let issue2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "开关关".into(),
            ..Default::default()
        })
        .unwrap();
    let issue2 = store
        .assign_issue(
            issue2.id,
            Some(AssignmentType::Worker),
            Some("node-b".to_string()),
            &actor,
        )
        .unwrap();
    let off = nemesis_config::BoardFlagConfig::default();
    assert!(!super::auto_dispatch_with_config(
        Some(&off),
        &store,
        &no_backend,
        &issue2,
        &actor,
    ));
    let comments2 = store.list_comments(issue2.id).unwrap();
    assert!(
        !comments2.iter().any(|c| c.content.contains("自动派发失败")),
        "gate off → no trace comment expected"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// Swarm：issue.plan 两段式拆解 + 依赖补派（cluster 编译时；无真实集群的
// 路径全部走诚实降级断言——自动派发的正路径由真机矩阵 / 覆盖）

/// 取 ctx 里 board store 的 Arc。
#[cfg(feature = "cluster")]
pub(super) fn store_of(ctx: &RequestContext) -> Arc<BoardStore> {
    ctx.state.board.as_ref().unwrap().store().clone()
}

/// ④-f/④-g 测试辅助：恒 None backend——派发波诚实停车（子单躺
/// Backlog）/ target 规则建单前拒绝。调用方（锚点/w5/auto_dispatch/
/// autopilot 直测族）全部集群形态 → helper 同闸；l23_tests 跨模块经
/// pub(super) 复用。
#[cfg(feature = "cluster")]
pub(super) fn no_backend(
    _: &str,
) -> Option<std::sync::Arc<dyn nemesis_workflow_core::backend::ExecutionBackend>> {
    None
}

/// 把 plan 预览直接种进缓存（绕过 LLM 一段；LLM 路径由 nemesis-board
/// planner 测试 + nemesis-agent spawn_detached 测试覆盖）。
#[cfg(feature = "cluster")]
fn seed_plan(plan_id: &str, issue_id: i64, subs: Vec<nemesis_board::PlannedSubIssue>) {
    super::PLAN_CACHE.lock().insert(
        plan_id.to_string(),
        super::PlanPreview {
            issue_id,
            subs,
            downgrades: Vec::new(),
            scope_expansions: Vec::new(),
            created_at: Instant::now(),
        },
    );
}

#[cfg(feature = "cluster")]
fn sub(title: &str, deps: Vec<usize>) -> nemesis_board::PlannedSubIssue {
    nemesis_board::PlannedSubIssue {
        title: title.to_string(),
        description: format!("{title} 的说明"),
        required_role: String::new(),
        required_tags: Vec::new(),
        required_profession: String::new(),
        required_backend: String::new(),
        required_capabilities: vec![],
        acceptance_criteria: format!("- [ ] {title} 验收"),
        depends_on: deps,
        milestone: false,
    }
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn issue_plan_missing_id_rejected() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-miss-id");
    let ctx = make_ctx_with_board(&dir);
    let err = dispatch(&ctx, "issue.plan", serde_json::json!({}))
        .await
        .expect_err("missing id must reject");
    assert!(err.contains("missing field: id"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn issue_plan_planning_requires_agent() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-no-agent");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "父任务" }),
    )
    .await
    .unwrap();
    let id = out.unwrap()["issue"]["id"].as_i64().unwrap();

    // agent_loop 未注入（AppState 测试臂恒 None）→ 诚实报错，不静默。
    let err = dispatch(&ctx, "issue.plan", serde_json::json!({ "id": id }))
        .await
        .expect_err("no agent loop must reject");
    assert!(err.contains("agent 未运行"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn issue_plan_confirm_unknown_plan_id_rejected() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-unknown-id");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "父任务" }),
    )
    .await
    .unwrap();
    let id = out.unwrap()["issue"]["id"].as_i64().unwrap();

    let err = dispatch(
        &ctx,
        "issue.plan",
        serde_json::json!({ "id": id, "plan_id": "plan-nope", "confirm": true }),
    )
    .await
    .expect_err("unknown plan_id must reject");
    assert!(err.contains("不存在或已被消费"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261209-039：plan.list 排序契约——新拆解在前（真实 created_at
/// 降序），running 条目追加垫底。此前按投影字段 created_ms（age）整表
/// Reverse = 最旧在前，与「刚出的计划等确认」意图相反——旧实现下
/// pl-order-old（回拨 120s）必排第一，本测试红。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn plan_list_newest_first_ordering() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-list-order");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "排序父单".into(),
            ..Default::default()
        })
        .unwrap();
    // 旧预览回拨 120s（TTL 600s 内存活）；纪元余量不足诚实跳过。
    let Some(older) = Instant::now().checked_sub(std::time::Duration::from_secs(120)) else {
        eprintln!("SKIP 排序断言：系统刚启动，Instant 纪元余量不足 120s");
        return;
    };
    super::PLAN_CACHE.lock().insert(
        "pl-order-old".to_string(),
        super::PlanPreview {
            issue_id: issue.id,
            subs: vec![sub("旧子单", vec![])],
            downgrades: Vec::new(),
            scope_expansions: Vec::new(),
            created_at: older,
        },
    );
    seed_plan("pl-order-new", issue.id, vec![sub("新子单", vec![])]);
    let out = dispatch(
        &ctx,
        "plan.list",
        serde_json::json!({ "issue_id": issue.id }),
    )
    .await
    .unwrap()
    .unwrap();
    let ids: Vec<&str> = out["plans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["plan_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids.first().copied(),
        Some("pl-order-new"),
        "新拆解应在前（BUG-20261209-039）: {ids:?}"
    );
    assert!(
        ids.contains(&"pl-order-old"),
        "旧预览仍在 TTL 内应保留: {ids:?}"
    );
    // 防御清理：static 进程级共享。
    super::PLAN_CACHE.lock().remove("pl-order-old");
    super::PLAN_CACHE.lock().remove("pl-order-new");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn issue_plan_confirm_wrong_issue_preserves_cache_and_consumes_once() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-mismatch");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let a = store
        .create_issue(nemesis_board::NewIssue {
            title: "父任务 A".into(),
            ..Default::default()
        })
        .unwrap();
    let b = store
        .create_issue(nemesis_board::NewIssue {
            title: "父任务 B".into(),
            ..Default::default()
        })
        .unwrap();
    seed_plan("plan-t3", a.id, vec![sub("子任务", vec![])]);

    // 贴错 issue → 拒绝且缓存保留（不误伤在途预览）。
    let err = dispatch(
        &ctx,
        "issue.plan",
        serde_json::json!({ "id": b.id, "plan_id": "plan-t3", "confirm": true }),
    )
    .await
    .expect_err("mismatched issue must reject");
    assert!(err.contains("不匹配"), "{err}");
    assert!(super::PLAN_CACHE.lock().contains_key("plan-t3"));

    // 正主确认 → 成功；且缓存一次性消费（重复确认拒绝）。
    let out = dispatch(
        &ctx,
        "issue.plan",
        serde_json::json!({ "id": a.id, "plan_id": "plan-t3", "confirm": true }),
    )
    .await
    .unwrap();
    let out = out.unwrap();
    assert_eq!(out["created"].as_array().unwrap().len(), 1);
    let err = dispatch(
        &ctx,
        "issue.plan",
        serde_json::json!({ "id": a.id, "plan_id": "plan-t3", "confirm": true }),
    )
    .await
    .expect_err("double confirm must reject");
    assert!(err.contains("不存在或已被消费"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn issue_plan_confirm_creates_children_with_deps_origin_and_honest_degrade() {
    // 注册表是进程级共享全局（BACKEND_REGISTRY_TEST_LOCK 纪律）——本测试
    // 的核心断言是「本地执行器缺席 → 首张自动波收 self 诚实降级 Err（⛔
    // 评论 + dispatched=0）」，前提 = 注册表无 "local" backend。挑战回路
    // 批新增的 shared_local_executor() 消费测试会在并行调度下先注册
    // （每次调用重注册自愈），缺清场时本测试的 ia 波收会成功（实录
    // 2026-12-03：全量并跑 dispatched=1 假红，solo 恒绿）。开场清场 +
    // 全程持锁对齐 mixed-pool 先例。
    //
    // ⚠ 锁序纪律（死锁实录 2026-12-03）：多锁共存时 BACKEND_REGISTRY_
    // TEST_LOCK **必须先于** PLAN_TEST_LOCK 取（fake_flow 与派发闸家族
    // 的既定全序）。本测试初版先 PLAN 后注册表，与 fake_flow 的
    // registry→plan 倒置成 AB-BA 环——全量并跑双双挂死并堵死全部后续
    // board 测试（输出零增长 + CPU 零增长定性）。已对齐全序。
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    clear_execution_backends();
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-confirm");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "重构存储层", "description": "拆成三步" }),
    )
    .await
    .unwrap();
    let parent_id = out.unwrap()["issue"]["id"].as_i64().unwrap();

    let mut s1 = sub("步骤一：抽接口", vec![]);
    s1.required_role = "worker".into();
    s1.required_tags = vec!["rust".into()];
    let s2 = sub("步骤二：换实现", vec![0]);
    let s3 = sub("步骤三：回归验证", vec![0, 1]);
    seed_plan("plan-t4", parent_id, vec![s1, s2, s3]);

    let out = dispatch(
        &ctx,
        "issue.plan",
        serde_json::json!({ "id": parent_id, "plan_id": "plan-t4", "confirm": true }),
    )
    .await
    .unwrap()
    .unwrap();
    let created: Vec<i64> = out["created"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert_eq!(created.len(), 3);
    assert_eq!(out["dispatched"], 0, "无集群 → 派发诚实降级为失败评论");

    // 落库语义：parent / origin=planner / required_* / 批内序号→id 依赖边。
    let [ia, ib, ic] = [created[0], created[1], created[2]];
    let child_a = store.get_issue(ia).unwrap();
    assert_eq!(child_a.parent_issue_id, Some(parent_id));
    assert_eq!(child_a.required_role.as_deref(), Some("worker"));
    assert_eq!(child_a.required_tags, vec!["rust".to_string()]);
    let origin = child_a.origin.as_ref().unwrap();
    assert_eq!(origin.origin_type, "planner");
    assert_eq!(origin.origin_id, format!("NB-{parent_id}"));
    assert_eq!(store.dependencies_of(ib).unwrap(), vec![ia]);
    assert_eq!(store.dependencies_of(ic).unwrap(), vec![ia, ib]);
    for cid in &created {
        assert_eq!(store.get_issue(*cid).unwrap().status, IssueStatus::Backlog);
    }
    // 双档拍板：无项目归属 = 默认本地档。首张（无依赖）自动波收 self →
    // 注册表无 "local" 槽 = 诚实 Err（⛔ 评论，不进 deferred）；后两张
    // 依赖未满足 → 走依赖闸暂缓进 deferred（标准流程，不刷评论——补派
    // 触发器会在依赖 done 后重试）。集群缺席 = 候选池空自然停车，不再
    // Err（③-c-2 派发核心化口径）。
    let deferred: Vec<i64> = out["deferred"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert_eq!(deferred, vec![ib, ic]);
    let comments_a = store.list_comments(ia).unwrap();
    assert!(
        comments_a.iter().any(
            |c| c.content.contains("⛔ 自动派发失败") && c.content.contains("本地执行器未装配")
        ),
        "first child (local tier, no local face) carries ⛔ honest-failure notice"
    );
    assert!(store.list_comments(ib).unwrap().is_empty());
    // 双档拍板：首张自动波是 Err 失败（⛔ 评论留痕、不进停车场），后两张
    // 依赖闸暂缓（deferred）——无任何停车臂触发 → 父单保持 Backlog。
    // （blocked 显形联动只在 sweep 停车臂：Err 失败的子单留在 Backlog 可
    // 经补派/手动重试，不是终态受阻，父单不该显形 blocked。）
    assert_eq!(
        store.get_issue(parent_id).unwrap().status,
        IssueStatus::Backlog
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn dispatch_subissue_auto_gates_dependency_status_and_active_dispatch() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("auto-gates");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父".into(),
            ..Default::default()
        })
        .unwrap();
    let a = store
        .create_issue(nemesis_board::NewIssue {
            title: "A".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let b = store
        .create_issue(nemesis_board::NewIssue {
            title: "B".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    store.set_issue_dependencies(b.id, &[a.id]).unwrap();

    // 依赖未满足 → Ok(None)（暂缓，不报错）。
    assert_eq!(
        super::dispatch_subissue_auto(&store, None, b.id, &actor, true).unwrap(),
        None
    );
    // 非待派状态（在途）→ Ok(None)。
    store
        .transition_issue(a.id, IssueStatus::InProgress, &actor)
        .unwrap();
    assert_eq!(
        super::dispatch_subissue_auto(&store, None, a.id, &actor, true).unwrap(),
        None
    );
    // 依赖 done 后放行 → 无集群（候选池空）走到目标解析停车路径：⏸
    // 暂缓评论落盘（证明已越过依赖闸——依赖未满足时在闸上早退
    // Ok(None)，不落评论）。集群缺席 = 候选池空自然停车，不再 Err
    // （③-c-2 派发核心化口径）。双档拍板：本单钉集群档——默认本地档
    // 自动波收 self 走本地面（注册表无 "local" 槽 = 诚实 Err），与本
    // 测试要验的「集群候选池空停车」是两条路。
    store
        .transition_issue(a.id, IssueStatus::Done, &actor)
        .unwrap();
    store
        .set_issue_execution(b.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    assert_eq!(
        super::dispatch_subissue_auto(&store, None, b.id, &actor, true).unwrap(),
        None
    );
    let comments_b = store.list_comments(b.id).unwrap();
    assert!(
        comments_b
            .iter()
            .any(|c| c.content.contains(nemesis_board::PARK_NOTICE_MARK)),
        "past dep gate + no cluster must park with ⏸ notice"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn sync_parent_status_all_done_cancel_gap_and_terminal_noop() {
    let dir = unique_dir("parent-sync");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    // 固定世界形态：自装共享录制器钩子（钉钩子与缺口评论的共存面——
    // 钩子只在 all_done 臂触发收口评审；缺口形态不触发钩子）。
    let _ = set_parent_review_hook(parent_hook_recorder());
    let actor = Actor::admin("test-session");

    // 场景 1：backlog 父单 + 全子单 done → 垫 in_progress 后进 in_review。
    let p1 = store
        .create_issue(nemesis_board::NewIssue {
            title: "父一".into(),
            ..Default::default()
        })
        .unwrap();
    let c1 = store
        .create_issue(nemesis_board::NewIssue {
            title: "子一".into(),
            parent_issue_id: Some(p1.id),
            ..Default::default()
        })
        .unwrap();
    let c2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "子二".into(),
            parent_issue_id: Some(p1.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(c1.id, IssueStatus::Done, &actor)
        .unwrap();
    store
        .transition_issue(c2.id, IssueStatus::Done, &actor)
        .unwrap();
    super::sync_parent_status(&store, p1.id, &actor).unwrap();
    assert_eq!(
        store.get_issue(p1.id).unwrap().status,
        IssueStatus::InReview
    );

    // 场景 2：有子单 cancelled → 收口 in_review + 系统评论标注缺口。
    let p2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "父二".into(),
            ..Default::default()
        })
        .unwrap();
    let d1 = store
        .create_issue(nemesis_board::NewIssue {
            title: "子甲".into(),
            parent_issue_id: Some(p2.id),
            ..Default::default()
        })
        .unwrap();
    let d2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "子乙".into(),
            parent_issue_id: Some(p2.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(d1.id, IssueStatus::Done, &actor)
        .unwrap();
    store
        .transition_issue(d2.id, IssueStatus::Cancelled, &actor)
        .unwrap();
    super::sync_parent_status(&store, p2.id, &actor).unwrap();
    assert_eq!(
        store.get_issue(p2.id).unwrap().status,
        IssueStatus::InReview
    );
    // 流程恢复（2026-12-08）：终局收口漏斗退役——cancelled 缺口形态停
    // 车等人，「等待人工裁决」缺口评论恒写（钩子只在 all_done 臂触发，
    // 与缺口评论共存不互斥）。
    assert!(
        store
            .list_comments(p2.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("子任务存在未完成项") && c.content.contains("cancelled")),
        "cancelled 缺口形态必须写缺口评论（停车等人）: {:?}",
        store
            .list_comments(p2.id)
            .unwrap()
            .iter()
            .map(|c| &c.content)
            .collect::<Vec<_>>()
    );

    // 场景 3：终态父单 no-op。
    store
        .transition_issue(p2.id, IssueStatus::Cancelled, &actor)
        .unwrap();
    super::sync_parent_status(&store, p2.id, &actor).unwrap();
    assert_eq!(
        store.get_issue(p2.id).unwrap().status,
        IssueStatus::Cancelled
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// NB-55 回归锁：CLI 直写 store 绕过 on_issue_settled（联动丢失形态）→
/// reconcile sweep 补联动（垫升 in_review + 缺口评论显形，停车等人）+
/// 可见面幂等（第二轮 sweep 不再命中——in_review 刻意不在签名射程，
/// 「评审已停车等人工」的父单归 replay/retrigger 与人工管辖）。
#[tokio::test]
async fn reconcile_parent_status_heals_cli_bypass_stuck_parent() {
    let dir = unique_dir("parent-reconcile");
    let ctx = make_ctx_with_board(&dir);
    // BUG-20261219-019：本测试无 cluster 闸，不能调 cluster 闸 helper
    // store_of（:2174 同闸约定），与文件主流内联提取形态对齐。
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let actor = Actor::admin("test-session");
    // 固定世界形态：自装共享录制器钩子（钉共存面：钩子只在 all_done 臂
    // 触发收口评审；cancelled 缺口形态走停车等人，缺口评论照写）。
    let _ = set_parent_review_hook(parent_hook_recorder());

    // NB-55 形态：顶层父单 + 子一 done + 子二 cancelled，全部走裸
    // transition_issue（模拟 CLI 收场——不经 on_issue_settled）。
    let p = store
        .create_issue(nemesis_board::NewIssue {
            title: "顶层契约单".into(),
            ..Default::default()
        })
        .unwrap();
    let c1 = store
        .create_issue(nemesis_board::NewIssue {
            title: "子交付".into(),
            parent_issue_id: Some(p.id),
            ..Default::default()
        })
        .unwrap();
    let c2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "续做裁决".into(),
            parent_issue_id: Some(p.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(c1.id, IssueStatus::Done, &actor)
        .unwrap();
    store
        .transition_issue(c2.id, IssueStatus::Cancelled, &actor)
        .unwrap();
    // 绕过形态实证：父单未联动（不是 in_review）。
    assert_ne!(
        store.get_issue(p.id).unwrap().status,
        IssueStatus::InReview,
        "CLI bypass simulation must leave parent un-synced"
    );

    // sweep 补联动：父单进 in_review + 缺口评论显形（cancelled 缺口形态
    // 停车等人——收口评审钩子只在 all_done 臂触发，此处不得命中）。
    let healed = super::reconcile_parent_status_all(&store, &actor);
    assert_eq!(healed, vec![p.id], "stuck parent must be healed");
    assert_eq!(store.get_issue(p.id).unwrap().status, IssueStatus::InReview);
    // 缺口评论在场即钉死走的是缺口臂（恢复后缺口臂不触钩子；录制器是
    // 进程级共享累积 Vec，跨测试并行下负向断言会串扰，不做）。
    assert!(
        store
            .list_comments(p.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("子任务存在未完成项") && c.content.contains("cancelled")),
        "缺口形态必须写缺口评论（停车等人显形）"
    );

    // 第二轮 sweep：p 已进 in_review（签名刻意不射程——「评审已停车等
    // 人工」归 replay/retrigger 与人工管辖），不再命中；可见面零变化
    // （幂等不变量）。
    let comments_before = store.list_comments(p.id).unwrap().len();
    let healed2 = super::reconcile_parent_status_all(&store, &actor);
    assert!(
        healed2.is_empty(),
        "in_review 父单不在 sweep 签名射程: {healed2:?}"
    );
    assert_eq!(store.get_issue(p.id).unwrap().status, IssueStatus::InReview);
    assert_eq!(
        store.list_comments(p.id).unwrap().len(),
        comments_before,
        "第二轮 sweep 不得产生任何新评论（可见面零变化）"
    );

    // 负例：子树有在途子单（in_progress）→ 不算卡死，不补联动。
    let p2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "在途父单".into(),
            ..Default::default()
        })
        .unwrap();
    let d1 = store
        .create_issue(nemesis_board::NewIssue {
            title: "在途子单".into(),
            parent_issue_id: Some(p2.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(d1.id, IssueStatus::InProgress, &actor)
        .unwrap();
    let healed3 = super::reconcile_parent_status_all(&store, &actor);
    assert!(
        !healed3.contains(&p2.id),
        "in-flight subtree must not be reconciled: {healed3:?}"
    );
    assert_ne!(
        store.get_issue(p2.id).unwrap().status,
        IssueStatus::InReview
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn sync_parent_status_all_done_blocked_by_finish_gate() {
    // 全 done 子树但子单存在未裁决 unknown → FINISH 谓词
    // 阻塞垫升/收口 + 缺口评论（C- 去重）；admin 评论裁决后重跑 sync
    // 放行垫升进 in_review。
    let dir = unique_dir("parent-sync-finish-gate");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");

    let p = store
        .create_issue(nemesis_board::NewIssue {
            title: "闸父单".into(),
            ..Default::default()
        })
        .unwrap();
    let c1 = store
        .create_issue(nemesis_board::NewIssue {
            title: "闸子甲".into(),
            parent_issue_id: Some(p.id),
            ..Default::default()
        })
        .unwrap();
    let c2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "闸子乙".into(),
            parent_issue_id: Some(p.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(c1.id, IssueStatus::Done, &actor)
        .unwrap();
    store
        .transition_issue(c2.id, IssueStatus::Done, &actor)
        .unwrap();
    // 子甲落盘未裁决 unknown（persist_unknowns 同款形态）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: c1.id,
            author: nemesis_board::Actor::system("board-review"),
            content: "❓ 评审存疑事项（unknown 清单，自动收口检查会核对裁决状态）：\nunknown: 副作用落点不明".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();

    super::sync_parent_status(&store, p.id, &actor).unwrap();
    assert_eq!(
        store.get_issue(p.id).unwrap().status,
        IssueStatus::Backlog,
        "FINISH 闸阻塞，父单不得垫升"
    );
    let comments = store.list_comments(p.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("FINISH 收口闸未满足")
                && c.content.contains("④ 存在未裁决 unknown 清单")
                && c.content.contains("副作用落点不明")),
        "缺口评论必须列出未裁决清单: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );

    // 重跑 sync：同内容缺口评论去重，不刷屏、仍阻塞。
    super::sync_parent_status(&store, p.id, &actor).unwrap();
    assert_eq!(store.get_issue(p.id).unwrap().status, IssueStatus::Backlog);
    let comments = store.list_comments(p.id).unwrap();
    assert_eq!(
        comments
            .iter()
            .filter(|c| c.content.contains("FINISH 收口闸未满足"))
            .count(),
        1,
        "同内容缺口评论必须去重"
    );

    // admin 评论裁决 → 放行：垫升 in_progress 后进 in_review。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: c1.id,
            author: Actor::admin("boss"),
            content: "已核实，副作用在沙盒内，裁决通过".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    super::sync_parent_status(&store, p.id, &actor).unwrap();
    assert_eq!(
        store.get_issue(p.id).unwrap().status,
        IssueStatus::InReview,
        "裁决后谓词放行，父单照常垫升收口"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn on_issue_settled_syncs_parent_and_attempts_redispatch() {
    let dir = unique_dir("settled");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父".into(),
            ..Default::default()
        })
        .unwrap();
    let a = store
        .create_issue(nemesis_board::NewIssue {
            title: "A".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let b = store
        .create_issue(nemesis_board::NewIssue {
            title: "B".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    store.set_issue_dependencies(b.id, &[a.id]).unwrap();
    // 双档拍板：B 钉集群档——默认本地档的补派波收 self 走本地面
    // （注册表无 "local" 槽 = ⛔ 诚实失败），与本测试要验的「无集群
    // 补派尝试 = ⏸ 停车」是两条路。
    store
        .set_issue_execution(b.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    // A 落定 done：父单联动（B 未 done → 不收口）+ B 补派尝试（依赖闸
    // 已放行，无集群 = 候选池空 → 停车路径落 ⏸ 暂缓评论留痕，B 保持
    // backlog 等 sweep 重试；a 已 done → 兄弟不全未开工，父单不转
    // blocked）。③-c-2 口径：集群缺席不再 Err。
    store
        .transition_issue(a.id, IssueStatus::Done, &actor)
        .unwrap();
    super::on_issue_settled(&store, None, a.id, &actor);
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::Backlog
    );
    let b_issue = store.get_issue(b.id).unwrap();
    assert_eq!(b_issue.status, IssueStatus::Backlog);
    let comments_b = store.list_comments(b.id).unwrap();
    assert!(
        comments_b
            .iter()
            .any(|c| c.content.contains(nemesis_board::PARK_NOTICE_MARK)),
        "redispatch attempt under no cluster must park with ⏸ notice"
    );

    // B 也落定 done → 父单收口 in_review。
    store
        .transition_issue(b.id, IssueStatus::Done, &actor)
        .unwrap();
    super::on_issue_settled(&store, None, b.id, &actor);
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- 环节封存臂（专家自动阶梯与环节封存计划 批 3 本地档接线回归锁）----

/// git 只读探针（测试内联：-C 目录 + 断言 stderr 进 panic 信息）。
#[cfg(feature = "cluster")]
fn seal_git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git spawn");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// 封存夹具：项目（directory=temp 目录含交付文件）+ 父单 + 子单。
#[cfg(feature = "cluster")]
fn seal_fixture(
    store: &Arc<BoardStore>,
    proj_dir: &std::path::Path,
) -> (
    nemesis_board::models::Project,
    nemesis_board::models::Issue,
    nemesis_board::models::Issue,
) {
    std::fs::create_dir_all(proj_dir).unwrap();
    std::fs::write(proj_dir.join("deliver.rs"), "fn main() {}").unwrap();
    let project = store
        .create_project(
            "封存项目",
            "",
            None,
            "📦",
            "",
            Some(proj_dir.to_str().unwrap()),
            None,
            nemesis_board::models::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父单交付".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let child = store
        .create_issue(nemesis_board::NewIssue {
            title: "子单搭建骨架".into(),
            project_id: Some(project.id),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    (project, parent, child)
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn 环节封存臂_子单done_项目目录入commit_评论回填_幂等防重() {
    let dir = unique_dir("seal-arm");
    let proj_dir = unique_dir("seal-arm-proj");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let (_project, _parent, child) = seal_fixture(&store, &proj_dir);

    // 验收评论（auto accept 形态：标记行 + 理由行）→ 落 done → settle。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: child.id,
            author: Actor::admin("boss"),
            content: "✅ agent 验收通过（board.auto_accept 已开启，自动收货）\n\n- 锚点全过（3/3）"
                .into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    store
        .transition_issue(child.id, IssueStatus::Done, &actor)
        .unwrap();
    super::on_issue_settled(&store, None, child.id, &actor);

    // git 效果面：项目目录已 git 化，msg 三段投影（summary 自最后一条
    // 验收评论的理由行；无指派缺省 self）。
    let log = seal_git(&proj_dir, &["log", "--format=%s"]);
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 1, "子单封存单 commit：{log}");
    assert!(
        lines[0].starts_with(&format!("{} 子单搭建骨架", child.number)),
        "msg 首段 = NB-N 标题：{}",
        lines[0]
    );
    assert!(
        lines[0].contains("锚点全过（3/3）"),
        "summary 投影自验收评论实质行（跳过 ✅ 标记行）：{}",
        lines[0]
    );
    assert!(
        lines[0].ends_with("worker=self"),
        "无指派缺省 self：{}",
        lines[0]
    );
    // 评论回填 📦（sha8 + 环节名）。
    let comments = store.list_comments(child.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("📦 已封存 commit")),
        "应有封存回填评论"
    );

    // 幂等防重：重入（reopen→done 重放形态）不重复打 commit。
    super::on_issue_settled(&store, None, child.id, &actor);
    let log2 = seal_git(&proj_dir, &["log", "--format=%s"]);
    assert_eq!(
        log2.lines().filter(|l| !l.trim().is_empty()).count(),
        1,
        "重入防重：{log2}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&proj_dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn 环节封存臂_父单收口_里程碑empty_commit_注记() {
    let dir = unique_dir("seal-milestone");
    let proj_dir = unique_dir("seal-milestone-proj");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let (_project, parent, child) = seal_fixture(&store, &proj_dir);

    // 子单先封存（建立 HEAD）；父单随后收口 = 里程碑臂（无新改动）。
    store
        .transition_issue(child.id, IssueStatus::Done, &actor)
        .unwrap();
    super::on_issue_settled(&store, None, child.id, &actor);
    store
        .transition_issue(parent.id, IssueStatus::Done, &actor)
        .unwrap();
    super::on_issue_settled(&store, None, parent.id, &actor);

    let log = seal_git(&proj_dir, &["log", "--format=%s"]);
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "子单环节 + 父单里程碑：{log}");
    assert!(
        lines[0].contains("父单收口里程碑"),
        "里程碑臂 summary：{}",
        lines[0]
    );
    // 里程碑注记进评论。
    let comments = store.list_comments(parent.id).unwrap();
    let seal_c = comments
        .iter()
        .find(|c| c.content.contains("📦 已封存 commit"))
        .expect("父单封存评论");
    assert!(seal_c.content.contains("无文件改动"), "{}", seal_c.content);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&proj_dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn 环节封存回滚衔接_revert_解析sha_反向commit_历史保留() {
    let dir = unique_dir("seal-rollback");
    let proj_dir = unique_dir("seal-rollback-proj");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let (_project, _parent, child) = seal_fixture(&store, &proj_dir);
    store
        .transition_issue(child.id, IssueStatus::Done, &actor)
        .unwrap();
    super::on_issue_settled(&store, None, child.id, &actor);
    let before = seal_git(&proj_dir, &["log", "--format=%H"]);
    assert_eq!(before.lines().count(), 1, "封存单 commit");

    // rollback 衔接（audit.rollback 臂同款调用）：从 📦 评论解析 sha8
    // → revert（反向 commit，历史保留）→ 工作树效果面回退。
    let issue = store.get_issue(child.id).unwrap();
    super::seal_revert_on_rollback(&store, &issue);
    let after = seal_git(&proj_dir, &["log", "--format=%H"]);
    assert_eq!(after.lines().count(), 2, "原 commit + 反向 commit");
    assert!(
        after.contains(before.trim()),
        "被 revert 的原 commit 仍在历史（非 reset）"
    );
    assert!(
        !proj_dir.join("deliver.rs").exists(),
        "revert 后交付文件回退"
    );
    let comments = store.list_comments(child.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("↩️ 环节封存回滚")),
        "应有回滚留痕评论"
    );

    // 无项目归属（主工作区散单）= 静默跳过不炸。
    let stray = store
        .create_issue(nemesis_board::NewIssue {
            title: "散单".into(),
            ..Default::default()
        })
        .unwrap();
    super::seal_revert_on_rollback(&store, &stray);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&proj_dir);
}

/// 集群档形态回归锁（批 4 两核实点）：①A 端档案目录（不填目录 = 自动
/// 分配 board-projects/<安全化名>/，与 WSAPI project.create 同源）git 化
/// 状态——档案合并管线（git2）先于封存把它 git 化且每次合入即 commit，
/// 封存内核 ensure_repo 幂等兼容既有仓库；②ingest 时序——merge 先于
/// review 先于 settle（评审读已合并目录），封存到达时 staged 恒空 =
/// 环节标记叠加（empty 臂），与 merge commit 在 git log 分层共存。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn 环节封存臂_集群档_档案目录已git化_封存环节标记叠加() {
    let dir = unique_dir("seal-cluster");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");

    // 自动分配目录（与 project.create 不填目录同源）。
    let auto =
        nemesis_board::archive::resolve_project_directory(None, &dir, "集群档案项目", &[]).unwrap();
    let project = store
        .create_project(
            "集群档案项目",
            "",
            None,
            "📦",
            "",
            Some(auto.to_str().unwrap()),
            None,
            nemesis_board::models::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    // 模拟档案管线既有形态：变更已合并入档并 commit（author=nemesis-board，
    // git_repo::merge_changeset 每次合入即 commit 的等价物）。
    std::fs::write(auto.join("merged.md"), "worker 交付").unwrap();
    seal_git(&auto, &["init"]);
    seal_git(&auto, &["config", "core.autocrlf", "false"]);
    seal_git(&auto, &["add", "-A"]);
    seal_git(
        &auto,
        &[
            "-c",
            "user.name=nemesis-board",
            "-c",
            "user.email=nemesis-board@localhost",
            "commit",
            "-m",
            "merge: worker 变更集",
        ],
    );

    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父单交付".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let child = store
        .create_issue(nemesis_board::NewIssue {
            title: "子单合并入档".into(),
            project_id: Some(project.id),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();

    // 子单验收落定 → 封存 = 环节标记叠加（内容已被 merge commit 收走 →
    // empty 臂），叠在 merge commit 之上。
    store
        .transition_issue(child.id, IssueStatus::Done, &actor)
        .unwrap();
    super::on_issue_settled(&store, None, child.id, &actor);

    let log = seal_git(&auto, &["log", "--format=%s"]);
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2, "merge commit + 封存标记：{log}");
    assert!(
        lines[0].starts_with(&format!("{} 子单合并入档", child.number)),
        "HEAD = 封存环节标记：{}",
        lines[0]
    );
    assert!(lines[0].ends_with("worker=self"), "{}", lines[0]);
    assert!(lines[1].contains("merge: worker 变更集"), "{}", lines[1]);

    // empty 臂评论注记（无文件改动——内容在 merge commit 里）。
    let comments = store.list_comments(child.id).unwrap();
    let seal_c = comments
        .iter()
        .find(|c| c.content.contains("📦 已封存 commit"))
        .expect("子单封存评论");
    assert!(seal_c.content.contains("无文件改动"), "{}", seal_c.content);

    // rollback 衔接：empty 标记 = 无文件效果可回退，诚实跳过 revert。
    let issue = store.get_issue(child.id).unwrap();
    super::seal_revert_on_rollback(&store, &issue);
    let log2 = seal_git(&auto, &["log", "--format=%s"]);
    assert_eq!(
        log2.lines().filter(|l| !l.trim().is_empty()).count(),
        2,
        "empty 标记不 revert（无文件效果）"
    );
    let comments2 = store.list_comments(child.id).unwrap();
    assert!(
        !comments2
            .iter()
            .any(|c| c.content.contains("↩️ 环节封存回滚失败")),
        "empty 跳过不产生失败留痕"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// Swarm 批次 E：讨论频道（channel.list / channel.messages / channel.post）

/// 假发言桥：记录调用并回固定首响（不写 store——web 层只负责桥接）。
struct FakeIngress(std::sync::Mutex<Vec<(String, String, i64, String)>>);

impl nemesis_board::service::DiscussionIngress for FakeIngress {
    fn post(
        &self,
        sender: &Actor,
        thread_kind: &str,
        thread_id: i64,
        _client_msg_id: &str,
        content: &str,
        _reply_to: Option<i64>,
        _kind_tag: &str,
    ) -> Result<serde_json::Value, String> {
        self.0.lock().unwrap().push((
            format!("{}/{}", sender.kind, sender.id),
            thread_kind.to_string(),
            thread_id,
            content.to_string(),
        ));
        Ok(serde_json::json!({ "message_id": 42, "seq": 7 }))
    }
}

#[tokio::test]
async fn test_channel_list_and_messages_pagination() {
    let dir = unique_dir("channel-list");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    store.ensure_default_channels().unwrap();
    let ctx = make_ctx_with_service(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
    );

    let out = dispatch(&ctx, "channel.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let channels = out["channels"].as_array().unwrap();
    assert_eq!(channels.len(), 4, "default #dev/#qa/#general/#team seeded");
    let cid = channels[0]["id"].as_i64().unwrap();

    // 直接经 store 造 3 条消息，验证 after_id 游标与 limit。
    for i in 0..3 {
        store
            .append_channel_message(nemesis_board::NewChannelMessage {
                channel_id: cid,
                sender: Actor::agent("node-b"),
                content: format!("msg-{i}"),
                parent_id: None,
                mtype: "text".to_string(),
            })
            .unwrap();
    }
    let out = dispatch(
        &ctx,
        "channel.messages",
        serde_json::json!({ "channel_id": cid }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["messages"].as_array().unwrap().len(), 3);

    let out = dispatch(
        &ctx,
        "channel.messages",
        serde_json::json!({ "channel_id": cid, "after_id": 2 }),
    )
    .await
    .unwrap()
    .unwrap();
    let msgs = out["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0]["id"], 3);

    let out = dispatch(
        &ctx,
        "channel.messages",
        serde_json::json!({ "channel_id": cid, "limit": 2 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["messages"].as_array().unwrap().len(), 2);

    // 缺 channel_id → 报错。
    assert!(
        dispatch(&ctx, "channel.messages", serde_json::json!({}))
            .await
            .is_err()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_channel_post_routes_through_ingress() {
    let dir = unique_dir("channel-post");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    store.ensure_default_channels().unwrap();
    let cid = store.list_channels().unwrap()[0].id;

    // 桥未装配 → 诚实拒绝。
    let ctx = make_ctx_with_service(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
    );
    let err = dispatch(
        &ctx,
        "channel.post",
        serde_json::json!({ "channel_id": cid, "content": "hi" }),
    )
    .await
    .expect_err("no ingress → honest error");
    assert!(err.contains("讨论总线未装配"), "got: {err}");

    // 注入假桥 → 发言经桥转发（sender=dashboard admin，内容原样）。
    let fake = Arc::new(FakeIngress(std::sync::Mutex::new(Vec::new())));
    let ctx = make_ctx_with_service(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator)
            .with_discussion(fake.clone()),
    );
    let out = dispatch(
        &ctx,
        "channel.post",
        serde_json::json!({ "channel_id": cid, "content": "帮我看看这个报错" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["posted"]["message_id"], 42);
    {
        let calls = fake.0.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "admin/dashboard");
        assert_eq!(calls[0].2, cid);
        assert_eq!(calls[0].3, "帮我看看这个报错");
    }

    // 空 content / 缺参 → 报错。
    assert!(
        dispatch(
            &ctx,
            "channel.post",
            serde_json::json!({ "channel_id": cid, "content": "  " })
        )
        .await
        .is_err()
    );
    assert!(
        dispatch(&ctx, "channel.post", serde_json::json!({ "content": "x" }))
            .await
            .is_err()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 全自动流转：board.config.get / board.config.set 配置 TAB 读写。

#[tokio::test]
async fn test_board_config_get_set_roundtrip() {
    let dir = unique_dir("config-roundtrip");
    let ctx = make_ctx_with_board(&dir);

    // 初始 get：board 段全默认（新键 auto_close_parent / unlimited_mode 均 false）。
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["auto_close_parent"], false);
    assert_eq!(out["unlimited_mode"], false);

    // set → updated:true；get 回读；盘上真实落盘。
    let out = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "unlimited_mode", "value": true }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["unlimited_mode"], true);
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["unlimited_mode"], true);

    // 嵌套键（plan.auto_confirm）与数字键同路。
    dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "plan.auto_confirm", "value": true }),
    )
    .await
    .unwrap()
    .unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["plan"]["auto_confirm"], true);

    // plan.allow_out_of_env_criteria（标准有效性闸批 1）：缺省 false（拦），
    // set true 落盘，回读 get 投影 plan 子对象。
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["plan"]["allow_out_of_env_criteria"], false);
    let out = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "plan.allow_out_of_env_criteria", "value": true }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["plan"]["allow_out_of_env_criteria"], true);
    // 类型错拒绝。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "plan.allow_out_of_env_criteria", "value": "yes" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("布尔"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

// /：conflict_auto_resolve 在 config.set 白名单内（缺省 false=human 档；
// 开 = AI 硬解漏斗）。这是 Dashboard 配置页切换冲突档位的唯一写入口。
#[tokio::test]
async fn test_board_config_set_conflict_auto_resolve_roundtrip() {
    let dir = unique_dir("config-conflict-auto-resolve");
    let ctx = make_ctx_with_board(&dir);

    // 初始 get：缺省 false（human 档）。
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["conflict_auto_resolve"], false);

    // set true → get 回读 + 盘上真实落盘。
    let out = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "conflict_auto_resolve", "value": true }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["conflict_auto_resolve"], true);
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["conflict_auto_resolve"], true);

    // 非布尔 loud 拒绝。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "conflict_auto_resolve", "value": "yes" }),
    )
    .await
    .expect_err("非布尔必须拒绝");
    assert!(err.contains("布尔"), "got: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

// expert_auto（本地档专家自动阶梯）：config.set 白名单 round-trip。缺省
// true（新默认）；false = 自动派发恒通用子代理（专家仅显式 expert:<slug>
// 定向）。这是 Dashboard 配置页「使用本地专家」开关的唯一写入口。
#[tokio::test]
async fn test_board_config_set_expert_auto_roundtrip() {
    let dir = unique_dir("config-expert-auto");
    let ctx = make_ctx_with_board(&dir);

    // 初始 get：缺省 true（新默认，与 BoardFlagConfig::default 同源）。
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["expert_auto"], true);

    // set false → get 回读 + 盘上真实落盘。
    let out = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "expert_auto", "value": false }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["expert_auto"], false);
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["expert_auto"], false);

    // 非布尔 loud 拒绝。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "expert_auto", "value": "yes" }),
    )
    .await
    .expect_err("非布尔必须拒绝");
    assert!(err.contains("布尔"), "got: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

// autonomy 自治模式总开关（"assisted"|"autonomous"）；
// 矛盾态两方向硬拒（autonomous 前置要求 unlimited=true / unlimited 关闭
// 前置要求 autonomy 非 autonomous），被拒写入不得落盘。
#[tokio::test]
async fn test_board_config_set_autonomy_contradiction_gates() {
    let dir = unique_dir("config-autonomy");
    let ctx = make_ctx_with_board(&dir);

    // 先落一次无害成功写入，保证盘上 config.json 存在（后续「盘不动」
    // 断言才有底物可读）。
    dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "unlimited_mode", "value": false }),
    )
    .await
    .unwrap()
    .unwrap();

    // 初始 get：缺省 assisted。
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["autonomy"], "assisted");

    // 未开 unlimited 时切 autonomous = 矛盾态硬拒，盘不动。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "autonomy", "value": "autonomous" }),
    )
    .await
    .expect_err("矛盾态必须硬拒");
    assert!(err.contains("unlimited_mode"), "got: {err}");
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    // 无害写入已把整个 board 段（含 autonomy 缺省值）落盘——被拒的写入
    // 不得改变它：盘上仍是 "assisted"。
    assert_eq!(
        raw["board"]["autonomy"], "assisted",
        "被拒的写入不得落盘: {raw}"
    );

    // 开 unlimited → autonomous 放行 + 回读 + 盘上真实落盘。
    dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "unlimited_mode", "value": true }),
    )
    .await
    .unwrap()
    .unwrap();
    dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "autonomy", "value": "autonomous" }),
    )
    .await
    .unwrap()
    .unwrap();
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["autonomy"], "autonomous");
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["autonomy"], "autonomous");

    // autonomous 在场时关 unlimited = 反方向矛盾态硬拒。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "unlimited_mode", "value": false }),
    )
    .await
    .expect_err("反方向矛盾态必须硬拒");
    assert!(err.contains("assisted"), "got: {err}");
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["unlimited_mode"], true, "被拒的关闭不得落盘");

    // 切回 assisted 后关 unlimited 放行。
    dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "autonomy", "value": "assisted" }),
    )
    .await
    .unwrap()
    .unwrap();
    dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "unlimited_mode", "value": false }),
    )
    .await
    .unwrap()
    .unwrap();
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["unlimited_mode"], false);
    assert_eq!(out["autonomy"], "assisted");

    // 非法档位 loud 拒绝（新键无旧形态要兼容，数字/布尔也拒）。
    for bad in [
        serde_json::json!("yolo"),
        serde_json::json!(1),
        serde_json::json!(true),
    ] {
        let err = dispatch(
            &ctx,
            "config.set",
            serde_json::json!({ "key": "autonomy", "value": bad }),
        )
        .await
        .expect_err("非法档位必须拒绝");
        assert!(err.contains("autonomy"), "got: {err}");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// 连续 UNSURE 停车阈值（用户：设置页缺旋钮）：白名单 + 回读 +
// 盘上落盘 roundtrip；0=不限合法。
#[tokio::test]
async fn test_board_config_set_max_unsure_streak_roundtrip() {
    let dir = unique_dir("config-max-unsure-streak");
    let ctx = make_ctx_with_board(&dir);

    // 初始 get：缺省 2（BoardReviewConfig::default 同源）。
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["review"]["max_unsure_streak"], 2);

    // set 11 → get 回读 + 盘上真实落盘（用户实测改 11 的场景）。
    let out = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.max_unsure_streak", "value": 11 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["review"]["max_unsure_streak"], 11);
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["review"]["max_unsure_streak"], 11);

    // 0=不限合法。
    let out = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.max_unsure_streak", "value": 0 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);

    // 非整数 loud 拒绝。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.max_unsure_streak", "value": "many" }),
    )
    .await
    .expect_err("非整数必须拒绝");
    assert!(err.contains("非负整数"), "got: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

// 需求级挑战回路三键（挑战回路批 7）：config.set 白名单 round-trip。
// challenge.enabled（总开关，缺省 true）+ challenge.max_amendment_rounds
// （链内修订轮数，缺省 2）+ challenge.max_chains_per_project（项目级链
// 上限，缺省 5）。issue 级链上限与 replan 阈值刻意 config-only（不入
// 白名单——未知键 loud 拒绝，防 Dashboard 误改运维旋钮）。
#[tokio::test]
async fn test_board_config_set_challenge_keys_roundtrip() {
    let dir = unique_dir("config-challenge-keys");
    let ctx = make_ctx_with_board(&dir);

    // 初始 get：缺省 true / 2 / 5（BoardChallengeConfig::default 同源）。
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["challenge"]["enabled"], true);
    assert_eq!(out["challenge"]["max_amendment_rounds"], 2);
    assert_eq!(out["challenge"]["max_chains_per_project"], 5);

    // 三键 set → get 回读 + 盘上真实落盘。
    for (key, value) in [
        ("challenge.enabled", serde_json::json!(false)),
        ("challenge.max_amendment_rounds", serde_json::json!(4)),
        ("challenge.max_chains_per_project", serde_json::json!(9)),
    ] {
        let out = dispatch(
            &ctx,
            "config.set",
            serde_json::json!({ "key": key, "value": value }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(out["updated"], true, "{key}");
    }
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["challenge"]["enabled"], false);
    assert_eq!(out["challenge"]["max_amendment_rounds"], 4);
    assert_eq!(out["challenge"]["max_chains_per_project"], 9);
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["challenge"]["enabled"], false);
    assert_eq!(raw["board"]["challenge"]["max_amendment_rounds"], 4);
    assert_eq!(raw["board"]["challenge"]["max_chains_per_project"], 9);

    // config-only 键（issue 级链上限 / replan 阈值）不在白名单——loud 拒绝。
    for key in [
        "challenge.max_chains_per_issue",
        "challenge.replan_min_scope",
    ] {
        let err = dispatch(
            &ctx,
            "config.set",
            serde_json::json!({ "key": key, "value": 3 }),
        )
        .await
        .expect_err("config-only 键必须 loud 拒绝");
        assert!(err.contains("未知或不允许"), "{key}: {err}");
    }

    // 非布尔 / 非整数 loud 拒绝。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "challenge.enabled", "value": "yes" }),
    )
    .await
    .expect_err("非布尔必须拒绝");
    assert!(err.contains("布尔"), "got: {err}");
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "challenge.max_amendment_rounds", "value": "few" }),
    )
    .await
    .expect_err("非整数必须拒绝");
    assert!(err.contains("非负整数"), "got: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_board_config_set_unknown_key_loud_rejects() {
    let dir = unique_dir("config-unknown-key");
    let ctx = make_ctx_with_board(&dir);

    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "evil_key", "value": true }),
    )
    .await
    .expect_err("whitelist外的键必须 loud 拒绝");
    assert!(err.contains("未知或不允许"), "got: {err}");
    assert!(
        err.contains("unlimited_mode"),
        "错误信息应列出允许键: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_board_config_set_wrong_type_rejects() {
    let dir = unique_dir("config-wrong-type");
    let ctx = make_ctx_with_board(&dir);

    // bool 键收到字符串 → 拒绝且盘上未半写。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "auto_accept", "value": "on" }),
    )
    .await
    .expect_err("wrong typed value must be rejected");
    assert!(err.contains("布尔"), "got: {err}");
    if let Ok(raw) = std::fs::read_to_string(dir.join("config.json")) {
        let raw: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(raw["board"]["auto_accept"], false, "拒绝后不得半写");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// 范围错误必须带字段名（BUG-20261117-083）：u32 溢出报错裸写「超出 u32 范
// 围」没有现场——多字段连设时用户无法定位是哪个键。budget/discussion 两族
// 与 review.professions.<slug> 动态键三臂全覆盖。
#[tokio::test]
async fn test_board_config_set_range_error_names_field() {
    let dir = unique_dir("config-range-error-field");
    let ctx = make_ctx_with_board(&dir);

    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "budget.max_send_retries", "value": 4294967296u64 }),
    )
    .await
    .expect_err("u32 溢出必须拒绝");
    assert!(
        err.contains("budget.max_send_retries"),
        "范围错误必须带字段名: {err}"
    );

    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "discussion.rate_limit_per_min", "value": 4294967296u64 }),
    )
    .await
    .expect_err("u32 溢出必须拒绝");
    assert!(
        err.contains("discussion.rate_limit_per_min"),
        "范围错误必须带字段名: {err}"
    );

    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.professions.dev.max_turns", "value": 4294967296u64 }),
    )
    .await
    .expect_err("u32 溢出必须拒绝");
    assert!(
        err.contains("review.professions.dev.max_turns"),
        "动态键范围错误必须带真实 slug 与维度: {err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// （职能→评审预设查表）：review.professions.<slug>.<field> 白名单键。
// 写入 → get 回读 + 盘上真实落盘；非法 slug/未知维度 loud 拒绝。
#[tokio::test]
async fn test_board_config_set_profession_preset_roundtrip() {
    let dir = unique_dir("config-profession-preset");
    let ctx = make_ctx_with_board(&dir);

    // 写两个 slug × 不同维度（部分维度缺省=Option None 语义）。
    for (key, value) in [
        ("review.professions.Product.max_turns", serde_json::json!(0)),
        ("review.professions.Product.checkers", serde_json::json!(2)),
        (
            "review.professions.Product.selfcheck",
            serde_json::json!(true),
        ),
        ("review.professions.dev:cuda.checkers", serde_json::json!(3)),
    ] {
        let out = dispatch(
            &ctx,
            "config.set",
            serde_json::json!({ "key": key, "value": value }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(out["updated"], true, "{key}");
    }

    // get 回读：slug 大小写归一（Product → product），嵌套结构完整。
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let product = &out["review"]["professions"]["product"];
    assert_eq!(product["max_turns"], 0);
    assert_eq!(product["checkers"], 2);
    assert_eq!(product["selfcheck"], true);
    assert_eq!(out["review"]["professions"]["dev:cuda"]["checkers"], 3);

    // 盘上真实落盘。
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(
        raw["board"]["review"]["professions"]["product"]["selfcheck"],
        true
    );

    // 非法 slug loud 拒绝（含空格/大写归一后仍非法的形态）。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.professions.BAD SLUG.checkers", "value": 1 }),
    )
    .await
    .expect_err("非法 slug 必须拒绝");
    assert!(err.contains("非法"), "got: {err}");

    // 未知维度 loud 拒绝。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.professions.dev.tier", "value": "big" }),
    )
    .await
    .expect_err("未知维度必须拒绝");
    assert!(err.contains("未知职能预设维度"), "got: {err}");

    // checkers 越界拒绝（消费侧 1..=5 收敛的前置镜像）。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.professions.dev.checkers", "value": 9 }),
    )
    .await
    .expect_err("checkers 越界必须拒绝");
    assert!(err.contains("1..=5"), "got: {err}");

    // null = 清除维度覆盖；三维度全空条目顺手删除（幂等，重复 null 不报错）。
    for key in [
        "review.professions.product.max_turns",
        "review.professions.product.checkers",
        "review.professions.product.selfcheck",
        "review.professions.dev:cuda.checkers",
        "review.professions.dev:cuda.checkers",
    ] {
        dispatch(
            &ctx,
            "config.set",
            serde_json::json!({ "key": key, "value": null }),
        )
        .await
        .unwrap()
        .unwrap();
    }
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert!(
        out["review"]["professions"].as_object().unwrap().is_empty(),
        "null 清除后 professions map 应为空: {:?}",
        out["review"]["professions"]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// 全自动流转： autopilot auto_plan / project auto_start / 项目
// 状态联动

/// 建一条 target 空（不预指派）+ 可调 auto_plan 的规则（经 store 落库——
/// fire_autopilot 尾部 mark_autopilot_run 要求规则真实存在；顺带覆盖
/// auto_plan 的 DB 写读回路）。
#[cfg(feature = "cluster")]
fn p3_ap(store: &BoardStore, name: &str, auto_plan: bool) -> nemesis_board::Autopilot {
    store
        .create_autopilot(&nemesis_board::NewAutopilot {
            mode: nemesis_board::models::AUTOPILOT_MODE_LIVE.to_string(),
            name: name.to_string(),
            cron: "0 9 * * *".to_string(),
            title: "周期任务 {date}".to_string(),
            description: "P3 测试".to_string(),
            priority: priority::MEDIUM,
            project_id: None,
            target: String::new(),
            enabled: true,
            auto_plan,
            acceptance_criteria: None,
            session_key: None,
        })
        .expect("create autopilot")
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_fire_autopilot_auto_plan_false_unchanged() {
    // auto_plan=false（存量默认）→ 行为与之前一致：只建单，auto_plan=null。
    let dir = unique_dir("ap-auto-plan-false");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let actor = nemesis_board::Actor::admin("admin");
    let out = fire_autopilot(
        &store,
        &no_backend,
        &p3_ap(&store, "常规", false),
        &actor,
        None,
    )
    .unwrap();
    assert_eq!(out["ran"], true);
    assert!(out["auto_plan"].is_null(), "auto_plan=false → null: {out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_fire_autopilot_passes_acceptance_criteria_to_issue() {
    // F-：规则带验收标准 → 触发建单透传给 issue（定时任务全自动验收
    // 的前提）；规则不填 → issue 验收标准为空（保守转人工语义不变）。
    let dir = unique_dir("ap-acceptance-passthrough");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let actor = nemesis_board::Actor::admin("admin");

    let n = nemesis_board::NewAutopilot {
        mode: nemesis_board::models::AUTOPILOT_MODE_LIVE.to_string(),
        name: "带标准".to_string(),
        cron: "0 9 * * *".to_string(),
        title: "周期任务 {date}".to_string(),
        description: "P3 测试".to_string(),
        priority: nemesis_board::models::priority::MEDIUM,
        project_id: None,
        target: String::new(),
        enabled: true,
        auto_plan: false,
        acceptance_criteria: Some("报告含时间与磁盘空间两项".to_string()),
        session_key: None,
    };
    let ap = store.create_autopilot(&n).unwrap();
    let out = fire_autopilot(&store, &no_backend, &ap, &actor, None).unwrap();
    let issue = store.get_issue(out["issue_id"].as_i64().unwrap()).unwrap();
    assert_eq!(
        issue.acceptance_criteria.as_deref(),
        Some("报告含时间与磁盘空间两项"),
        "验收标准应透传到 issue: {:?}",
        issue.acceptance_criteria
    );

    let ap_empty = p3_ap(&store, "不填", false);
    let out2 = fire_autopilot(&store, &no_backend, &ap_empty, &actor, None).unwrap();
    let issue2 = store.get_issue(out2["issue_id"].as_i64().unwrap()).unwrap();
    // 契约更新（根修）：规则不填 → issue 萭 store 自动
    // 生成 AC（任务形态）——此前「为空保守转人工」语义被自动生成取代，
    // 定时建单同样不再裸奔进评审。
    assert!(
        issue2
            .acceptance_criteria
            .as_deref()
            .map(|ac| ac.starts_with("（系统自动生成）") && ac.contains("目标已达成并验证"))
            .unwrap_or(false),
        "规则不填 → 自动生成 AC: {:?}",
        issue2.acceptance_criteria
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_fire_autopilot_auto_plan_true_without_context_seam_passthrough() {
    // ④-d：CLI 手跑（auto_plan=None）+ auto_plan=true → web 臂把 None
    // 透传 S3 接缝，skipped 判定在 bot 效果层（double 模拟其响应形态；
    // 槽是进程级全局，持锁串行防互踩）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("ap-auto-plan-cli");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let actor = nemesis_board::Actor::admin("admin");
    let got_none = Arc::new(std::sync::atomic::AtomicBool::new(false));
    effect_seams::install_autoplan_fire(Arc::new({
        let got_none = got_none.clone();
        move |req| {
            if req.auto_plan.is_none() {
                got_none.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(serde_json::json!({
                "status": "skipped",
                "reason": "auto_plan=true 但本入口无 moderator/事件上下文（CLI 手跑），未触发拆解",
            }))
        }
    }));
    let out = fire_autopilot(
        &store,
        &no_backend,
        &p3_ap(&store, "CLI 触发", true),
        &actor,
        None,
    )
    .unwrap();
    assert_eq!(out["auto_plan"]["status"], "skipped");
    assert!(
        out["auto_plan"]["reason"]
            .as_str()
            .unwrap()
            .contains("无 moderator/事件上下文"),
        "reason 应说明入口缺上下文: {out}"
    );
    assert!(
        got_none.load(std::sync::atomic::Ordering::SeqCst),
        "web 臂应把 auto_plan=None 透传接缝"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_fire_autopilot_auto_plan_true_empty_seam_slot_reports_failed() {
    // ④-d：S3 接缝 Err → auto_plan 落 failed JSON 诚实降级，cron 回调不炸。
    // 装「拒绝 double」模拟槽空（S1/S3 槽是进程级全局且装后不清除——其他
    // 装 double 的测试先跑会让真槽非空，拒绝 double 保证顺序无关；真实
    // 槽空文案由 effect_seams 槽空臂与 bot 侧测试覆盖）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("ap-auto-plan-empty-slot");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let actor = nemesis_board::Actor::admin("admin");
    let ap_ctx = AutoPlanContext {
        moderator_slot: Arc::new(parking_lot::RwLock::new(None)), // 永不填充
        home: dir.clone(),
        hub: None,
    };
    effect_seams::install_autoplan_fire(Arc::new(|_req| {
        Err("autopilot 发车效果面未装配（gateway 未安装 board 效果层）".to_string())
    }));
    let out = fire_autopilot(
        &store,
        &no_backend,
        &p3_ap(&store, "槽空", true),
        &actor,
        Some(&ap_ctx),
    )
    .unwrap();
    assert_eq!(out["auto_plan"]["status"], "failed");
    assert!(
        out["auto_plan"]["reason"]
            .as_str()
            .unwrap()
            .contains("autopilot 发车效果面未装配"),
        "reason 应说明接缝槽空: {out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_project_create_auto_start_builds_parent_issue() {
    // auto_start=true → 建父单（title=项目名 / project_id 绑定 /
    // origin=project / acceptance_criteria 透传）；agent 未运行 → 诚实降级
    // 评论一次（幂等：不重复发车）。
    let dir = unique_dir("project-auto-start");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({
            "name": "自动启动项目",
            "description": "建项目即启动",
            "acceptance_criteria": "1. 父单自动建\n2. 拆解可发车",
            "auto_start": true,
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let pid = out["project"]["id"].as_i64().unwrap();
    let started = out["auto_start"]["issue_number"]
        .as_str()
        .expect("auto_start 应返回父单单号");
    let issue = store.get_issue_by_number(started).expect("父单应已落库");
    assert_eq!(issue.title, "自动启动项目");
    assert_eq!(issue.project_id, Some(pid));
    assert_eq!(
        issue.acceptance_criteria.as_deref(),
        Some("1. 父单自动建\n2. 拆解可发车")
    );
    assert_eq!(
        issue.origin.as_ref().map(|o| o.origin_type.as_str()),
        Some("project")
    );
    assert_eq!(
        issue.origin.as_ref().map(|o| o.origin_id.as_str()),
        Some(pid.to_string().as_str())
    );
    // agent 未运行（测试 ctx.agent_loop=None）→ 降级评论恰一条。
    let comments = store.list_comments(issue.id).unwrap();
    let degrades = comments
        .iter()
        .filter(|c| c.content.contains("未自动拆解"))
        .count();
    assert_eq!(degrades, 1, "诚实降级评论应恰好一条: {comments:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_project_create_auto_start_false_keeps_legacy_behavior() {
    // auto_start 缺省 false（保守默认）→ 不建父单，响应无 auto_start 字段。
    let dir = unique_dir("project-no-auto-start");
    let ctx = make_ctx_with_board(&dir);
    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "普通项目", "description": "x" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(out.get("auto_start").is_none(), "存量行为不变: {out}");
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let issues = store
        .list_issues(&nemesis_board::IssueFilter::default())
        .unwrap();
    assert!(issues.is_empty(), "不应有父单: {issues:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_link_project_on_dispatch_transitions_and_guards() {
    // Active + project_id 非空 → in_progress；project_id 空 / 非 Active
    // 状态不联动（回归保护）。
    let dir = unique_dir("link-project-dispatch");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let pid = store
        .create_project(
            "联动项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    // ① project_id=None → 不联动。
    link_project_on_dispatch(&store, None);
    assert_eq!(store.get_project(pid).unwrap().status, "active");
    // ② Active + 有 project_id → in_progress。
    link_project_on_dispatch(&store, Some(pid));
    assert_eq!(store.get_project(pid).unwrap().status, "in_progress");
    // ③ 非 Active（已 in_progress）→ 不动（不回退不重复写）。
    link_project_on_dispatch(&store, Some(pid));
    assert_eq!(store.get_project(pid).unwrap().status, "in_progress");
    // ④ archived → 不联动。
    store
        .update_project(
            pid,
            &nemesis_board::ProjectPatch {
                status: Some("archived".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    link_project_on_dispatch(&store, Some(pid));
    assert_eq!(store.get_project(pid).unwrap().status, "archived");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_confirm_plan_subs_inherit_parent_project_id() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    // 回归（实证缺口）：confirm_plan 落库的子单必须继承父单
    // project_id——派发联动 link_project_on_dispatch 读的是子单自己的
    // project_id，缺继承则项目永远停在 active。
    let dir = unique_dir("confirm-plan-inherit-project");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let pid = store
        .create_project(
            "继承项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父单".to_string(),
            project_id: Some(pid),
            creator: nemesis_board::Actor::system("board"),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    confirm_plan(
        &store,
        &[], // 集群未装配 → 候选池空，派发波诚实停车（不撞本断言关注点）
        &no_backend,
        &parent,
        vec![nemesis_board::PlannedSubIssue {
            title: "子单".to_string(),
            description: String::new(),
            required_role: String::new(),
            required_tags: Vec::new(),
            required_profession: String::new(),
            required_backend: String::new(),
            required_capabilities: vec![],
            acceptance_criteria: String::new(),
            depends_on: Vec::new(),
            milestone: false,
        }],
        &nemesis_board::Actor::system("board"),
        &[],
    )
    .unwrap();
    // 按 project 过滤 + 标题查询定位子单（同时验证项目过滤视图含子单）。
    let subs = store
        .list_issues(&nemesis_board::IssueFilter {
            project_id: Some(pid),
            query: Some("子单".to_string()),
            ..nemesis_board::IssueFilter::default()
        })
        .unwrap();
    assert_eq!(subs.len(), 1, "项目视图应恰好含这个子单: {subs:?}");
    assert_eq!(
        subs[0].project_id,
        Some(pid),
        "子单必须继承父单 project_id（F2 联动数据源）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_issue_plan_via_handler_one_shot_planning() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    // pub 化回归保护：WSAPI issue.plan 一段入口行为不变（async 规划中，
    // agent 未运行时诚实报错——报错文案带「agent 未运行」）。
    let dir = unique_dir("issue-plan-regression");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "待拆解".to_string(),
            ..Default::default()
        })
        .unwrap();
    let err = dispatch(&ctx, "issue.plan", serde_json::json!({ "id": issue.id }))
        .await
        .expect_err("agent 未运行必须诚实报错");
    assert!(err.contains("agent 未运行"), "got: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}

// 全自动流转：项目收口触发面（eligible 矩阵 + notify 守卫）+ config
// review/budget 新键回读

/// eligible 夹具：项目 + 若干顶层父单（前 done_parents 个落 done）。
#[cfg(feature = "cluster")]
fn f3_project_with_parents(
    store: &BoardStore,
    name: &str,
    parents: usize,
    done_parents: usize,
) -> i64 {
    use nemesis_board::models::IssueStatus;
    let pid = store
        .create_project(
            name,
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let creator = nemesis_board::Actor::agent("node-a");
    for i in 0..parents {
        let issue = store
            .create_issue(nemesis_board::NewIssue {
                title: format!("{name}父{i}"),
                creator: creator.clone(),
                project_id: Some(pid),
                ..nemesis_board::NewIssue::default()
            })
            .unwrap();
        if i < done_parents {
            store
                .transition_issue(issue.id, IssueStatus::InProgress, &creator)
                .unwrap();
            store
                .transition_issue(issue.id, IssueStatus::Done, &creator)
                .unwrap();
        }
    }
    pid
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_project_completion_eligible_matrix() {
    let dir = unique_dir("f3-eligible");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);

    // 不存在的项目 → false。
    assert!(!project_completion_eligible(&store, 999_999));

    // 空项目（无顶层父单）→ false。
    let empty = store
        .create_project(
            "空项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    assert!(!project_completion_eligible(&store, empty));

    // 全部顶层父单 done → true（首派联动后项目已在 in_progress 主链）。
    let all_done = f3_project_with_parents(&store, "全done项目", 2, 2);
    assert!(project_completion_eligible(&store, all_done));

    // 存在未 done 顶层父单 → false。
    let partial = f3_project_with_parents(&store, "半done项目", 2, 1);
    assert!(!project_completion_eligible(&store, partial));

    // 子单 done 但父单未 done → false（只有顶层父单是触发面）。
    let pid = store
        .create_project(
            "子done项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let creator = nemesis_board::Actor::agent("node-a");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "未done父单".to_string(),
            creator: creator.clone(),
            project_id: Some(pid),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    let child = store
        .create_issue(nemesis_board::NewIssue {
            title: "done子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            project_id: Some(pid),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    store
        .transition_issue(child.id, nemesis_board::models::IssueStatus::Done, &creator)
        .unwrap();
    assert!(!project_completion_eligible(&store, pid));

    // 修复2：伞单（origin_type=project，project.create 自动启动建出的
    // 容器单）不挡资格——伞单 backlog + 实单全 done → true。
    let umb = store
        .create_project(
            "伞单项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let creator2 = nemesis_board::Actor::agent("node-a");
    store
        .create_issue(nemesis_board::NewIssue {
            title: "伞单项目".to_string(),
            creator: creator2.clone(),
            project_id: Some(umb),
            origin: Some(nemesis_board::models::TaskOrigin {
                origin_type: "project".to_string(),
                origin_id: umb.to_string(),
                origin_meta: Default::default(),
            }),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    let real_top = store
        .create_issue(nemesis_board::NewIssue {
            title: "实单".to_string(),
            creator: creator2.clone(),
            project_id: Some(umb),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    store
        .transition_issue(
            real_top.id,
            nemesis_board::models::IssueStatus::Done,
            &creator2,
        )
        .unwrap();
    assert!(project_completion_eligible(&store, umb));

    // BUG 2026-12-01 扁平树兼容：伞单直挂实单（parent_issue_id=伞单）——
    // 顶层实单为空，实单全集口径下资格照常成立；存在未 done 实单仍 false。
    let flat = store
        .create_project(
            "扁平树项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let creator3 = nemesis_board::Actor::agent("node-a");
    let flat_umb = store
        .create_issue(nemesis_board::NewIssue {
            title: "扁平树项目".to_string(),
            creator: creator3.clone(),
            project_id: Some(flat),
            origin: Some(nemesis_board::models::TaskOrigin {
                origin_type: "project".to_string(),
                origin_id: flat.to_string(),
                origin_meta: Default::default(),
            }),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    assert!(
        is_umbrella_issue(&flat_umb) && flat_umb.parent_issue_id.is_none(),
        "夹具自检：伞单直挂形态（顶层、origin=project）"
    );
    let flat_a = store
        .create_issue(nemesis_board::NewIssue {
            title: "扁平实单甲".to_string(),
            creator: creator3.clone(),
            project_id: Some(flat),
            parent_issue_id: Some(flat_umb.id),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    let flat_b = store
        .create_issue(nemesis_board::NewIssue {
            title: "扁平实单乙".to_string(),
            creator: creator3.clone(),
            project_id: Some(flat),
            parent_issue_id: Some(flat_umb.id),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    let done_status = nemesis_board::models::IssueStatus::Done;
    store
        .transition_issue(flat_a.id, done_status, &creator3)
        .unwrap();
    store
        .transition_issue(flat_b.id, done_status, &creator3)
        .unwrap();
    assert!(
        project_completion_eligible(&store, flat),
        "伞单直挂实单全 done = 扁平树资格成立（顶层实单为空不得卡死收口）"
    );

    // 扁平树混入一单未 done（done 是终态不可回退，新建保持初始态）→ false
    // （实单全集口径，任意深度参与判定）。
    let flat_c = store
        .create_issue(nemesis_board::NewIssue {
            title: "扁平实单丙".to_string(),
            creator: creator3.clone(),
            project_id: Some(flat),
            parent_issue_id: Some(flat_umb.id),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    assert!(!project_completion_eligible(&store, flat));

    // BUG 2026-12-01 生产审计：cancelled 是终态不挡资格（settled 语义，
    // 与父单收口闸 {done, cancelled} 同款）——范围缺口裁决在评审侧范围
    // 缺口臂；严格全 done 会让评审侧臂不可达、项目静默卡死。扁平实单丙
    // 走 cancelled 终态 → 资格恢复成立。
    store
        .transition_issue(
            flat_c.id,
            nemesis_board::models::IssueStatus::Cancelled,
            &creator3,
        )
        .unwrap();
    assert!(
        project_completion_eligible(&store, flat),
        "实单全集终态闭包（done+cancelled）= 资格成立，范围缺口留评审侧裁决"
    );

    // 全壳单（仅伞单、无实单）→ false（资格判定非空实单集）。
    let shell_only = store
        .create_project(
            "纯壳项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    store
        .create_issue(nemesis_board::NewIssue {
            title: "纯壳项目".to_string(),
            creator: creator2,
            project_id: Some(shell_only),
            origin: Some(nemesis_board::models::TaskOrigin {
                origin_type: "project".to_string(),
                origin_id: shell_only.to_string(),
                origin_meta: Default::default(),
            }),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    assert!(!project_completion_eligible(&store, shell_only));

    // BUG 2026-12-08（测试结论主语）：真测试单（无 [REVIEW] 标记）最新
    // 结论 FAIL → 资格 false（对照——质量闸语义保持不变）；评审单（test-*
    // 职能 + [REVIEW] 声明）同样携带 FAIL 结论 → 资格 true（结论对象是被
    // 评审文档，FAIL 是评审正常产出，不挡收口——否则评审单 done 后项目
    // 永久收不了口：评审单不会被重跑，最新结论恒 FAIL）。
    let tv_ctl = store
        .create_project(
            "结论对照项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let creator4 = nemesis_board::Actor::agent("node-a");
    let ctl_ticket = store
        .create_issue(nemesis_board::NewIssue {
            title: "黑盒验收".to_string(),
            creator: creator4.clone(),
            project_id: Some(tv_ctl),
            required_profession: Some("test-blackbox".to_string()),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    let done_status = nemesis_board::models::IssueStatus::Done;
    store
        .transition_issue(
            ctl_ticket.id,
            nemesis_board::models::IssueStatus::InProgress,
            &creator4,
        )
        .unwrap();
    store
        .transition_issue(ctl_ticket.id, done_status, &creator4)
        .unwrap();
    let fail_verdict = "<TEST_VERDICT>FAIL</TEST_VERDICT>\n<TEST_FAILED_AC>AC-02</TEST_FAILED_AC>";
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: ctl_ticket.id,
            author: nemesis_board::Actor::agent("self"),
            content: fail_verdict.into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    assert!(
        !project_completion_eligible(&store, tv_ctl),
        "真测试单 FAIL 挡收口（质量闸语义保持）"
    );

    let tv_review = store
        .create_project(
            "评审单项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let review_ticket = store
        .create_issue(nemesis_board::NewIssue {
            title: "评审PRD可测性".to_string(),
            creator: creator4.clone(),
            project_id: Some(tv_review),
            required_profession: Some("test-whitebox".to_string()),
            acceptance_criteria: Some(
                "[REVIEW] code/docs/prd.md\n[TOUCH] code/docs/testability-review.md".to_string(),
            ),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    store
        .transition_issue(
            review_ticket.id,
            nemesis_board::models::IssueStatus::InProgress,
            &creator4,
        )
        .unwrap();
    store
        .transition_issue(review_ticket.id, done_status, &creator4)
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: review_ticket.id,
            author: nemesis_board::Actor::agent("self"),
            content: fail_verdict.into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    assert!(
        project_completion_eligible(&store, tv_review),
        "评审单（[REVIEW] 声明）FAIL 不挡收口（BUG 2026-12-08 回归锁）"
    );

    // 标准有效性闸批 5：真测试单 BLOCKED 挡收口（受阻≠通过——未真实验
    // 证的项目不得假 completed；收口闸与 FAIL 同口径）。
    let tv_blocked = store
        .create_project(
            "受阻项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let blocked_ticket = store
        .create_issue(nemesis_board::NewIssue {
            title: "黑盒验收受阻".to_string(),
            creator: creator4.clone(),
            project_id: Some(tv_blocked),
            required_profession: Some("test-blackbox".to_string()),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    store
        .transition_issue(
            blocked_ticket.id,
            nemesis_board::models::IssueStatus::InProgress,
            &creator4,
        )
        .unwrap();
    store
        .transition_issue(blocked_ticket.id, done_status, &creator4)
        .unwrap();
    let blocked_verdict =
        "<TEST_VERDICT>BLOCKED</TEST_VERDICT>\n<TEST_BLOCKED_AC>AC-19</TEST_BLOCKED_AC>";
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: blocked_ticket.id,
            author: nemesis_board::Actor::agent("self"),
            content: blocked_verdict.into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    assert!(
        !project_completion_eligible(&store, tv_blocked),
        "真测试单 BLOCKED 挡收口（受阻≠通过，批 5 三值化收口闸）"
    );

    // completed 项目 → false（已收口不重触发）。
    store
        .update_project(
            all_done,
            &nemesis_board::ProjectPatch {
                status: Some("in_progress".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .update_project(
            all_done,
            &nemesis_board::ProjectPatch {
                status: Some("completed".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!project_completion_eligible(&store, all_done));

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_notify_project_review_guards_and_hook_fire() {
    let dir = unique_dir("f3-notify");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    // 进程级 OnceLock：装配权可能被 agt_hook_setters 用例抢先（同一共享
    // 录制器 AGT_PROJECT_REVIEW_FIRED，赢家装配）；set 失败 = 已注册同源
    // 闭包，直接用。先清空录制器保证断言与本用例自身触发一一对应。
    let _ = set_project_review_hook(std::sync::Arc::new(|pid| {
        AGT_PROJECT_REVIEW_FIRED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pid);
    }));
    AGT_PROJECT_REVIEW_FIRED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    let fired = &AGT_PROJECT_REVIEW_FIRED;

    // ① 时序缺口回归锁（BUG-1 真根因）：顶层父单先落 done、子单还挂着
    // （评审中/未完成）→ 资格未齐不 fire。旧触发面只认「顶层父单落 done
    // 事件」，此刻资格检查失败即静默 no-op——正是 NB-22 实录（顶层 03:06
    // done 时 NB-50 还在 in_review → 永不补触发 → 项目挂 in_progress 零
    // 指引）。修复后触发面 = 任意单落定都查资格；此步只是资格未齐挡住。
    let pid = f3_project_with_parents(&store, "notify全done", 1, 1);
    let top = store
        .list_issues(&nemesis_board::IssueFilter {
            project_id: Some(pid),
            ..nemesis_board::IssueFilter::default()
        })
        .unwrap()
        .into_iter()
        .find(|i| i.parent_issue_id.is_none())
        .unwrap();
    let sub = store
        .create_issue(nemesis_board::NewIssue {
            title: "notify子单".to_string(),
            creator: nemesis_board::Actor::agent("node-a"),
            parent_issue_id: Some(top.id),
            project_id: Some(pid),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    notify_project_review_on_parent_done(&store, top.id);
    assert!(
        fired.lock().unwrap().is_empty(),
        "资格未齐（子单未落定）不得触发项目收口"
    );

    // ② 子单随后落定 → 子单调用也必须补触发（BUG-1 修复点：触发面不再
    // 过滤子单/伞单——后收场子单是补齐资格的最后一环，被过滤 = 时序缺口
    // 永不闭合）。修复前此调用被 `parent_issue_id.is_none()` 过滤静默
    // return，项目永久挂 in_progress。
    store
        .transition_issue(
            sub.id,
            nemesis_board::models::IssueStatus::Done,
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    notify_project_review_on_parent_done(&store, sub.id);
    assert_eq!(
        fired.lock().unwrap().as_slice(),
        &[pid],
        "子单落定补齐资格必须触发收口 hook（BUG-1 时序缺口回归锁）"
    );

    // ③ 不合格项目（父单未全 done）→ 不 fire。
    let partial = f3_project_with_parents(&store, "notify半done", 2, 1);
    let partial_top = store
        .list_issues(&nemesis_board::IssueFilter {
            project_id: Some(partial),
            ..nemesis_board::IssueFilter::default()
        })
        .unwrap()
        .into_iter()
        .find(|i| i.parent_issue_id.is_none())
        .unwrap();
    notify_project_review_on_parent_done(&store, partial_top.id);
    assert_eq!(fired.lock().unwrap().len(), 1, "不合格项目不得追加 fire");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_board_config_review_budget_keys_roundtrip() {
    let dir = unique_dir("config-review-budget");
    let ctx = make_ctx_with_board(&dir);

    // 初始默认值回读（新键全部 serde default）。
    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    // 评审取证轮数默认 0=不限（预算耗尽根修；
    // doom-loop/estop 守卫仍在，0 语义安全）。
    assert_eq!(out["review"]["max_turns"], 0);
    assert_eq!(out["review"]["selfcheck"], false);
    assert_eq!(out["review"]["auto_close_project"], false);
    assert_eq!(out["budget"]["max_subissues_per_parent"], 20);
    assert_eq!(out["budget"]["max_total_redispatch"], 0);
    assert_eq!(out["budget"]["wall_clock_budget_secs"], 0);
    assert_eq!(out["review"]["checkers"], 1);
    assert_eq!(out["budget"]["max_tokens_per_parent"], 0);
    // 送达失败重试熔断默认开（5 次，自动循环默认带护栏）。
    assert_eq!(out["budget"]["max_send_retries"], 5);
    // 接力确认默认关 + 自继续 2 轮（2026-12-01 relay-confirm D11）。
    assert_eq!(out["relay"]["enabled"], false);
    assert_eq!(out["relay"]["self_relay_max"], 2);

    // 九键 set → 盘上真实落盘回读。
    for (key, value) in [
        ("review.max_turns", serde_json::json!(3)),
        ("review.selfcheck", serde_json::json!(true)),
        ("review.auto_close_project", serde_json::json!(true)),
        ("budget.max_subissues_per_parent", serde_json::json!(10)),
        ("budget.max_total_redispatch", serde_json::json!(5)),
        ("budget.wall_clock_budget_secs", serde_json::json!(3600)),
        ("review.checkers", serde_json::json!(3)),
        ("budget.max_tokens_per_parent", serde_json::json!(100000)),
        ("budget.max_send_retries", serde_json::json!(7)),
        ("relay.enabled", serde_json::json!(true)),
        ("relay.self_relay_max", serde_json::json!(4)),
    ] {
        let out = dispatch(
            &ctx,
            "config.set",
            serde_json::json!({ "key": key, "value": value }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(out["updated"], true, "set {key} 应成功");
    }
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["review"]["max_turns"], 3);
    assert_eq!(raw["board"]["review"]["selfcheck"], true);
    assert_eq!(raw["board"]["review"]["auto_close_project"], true);
    assert_eq!(raw["board"]["budget"]["max_subissues_per_parent"], 10);
    assert_eq!(raw["board"]["budget"]["max_total_redispatch"], 5);
    assert_eq!(raw["board"]["budget"]["wall_clock_budget_secs"], 3600);
    assert_eq!(raw["board"]["review"]["checkers"], 3);
    assert_eq!(raw["board"]["budget"]["max_tokens_per_parent"], 100000);
    assert_eq!(raw["board"]["budget"]["max_send_retries"], 7);
    assert_eq!(raw["board"]["relay"]["enabled"], true);
    assert_eq!(raw["board"]["relay"]["self_relay_max"], 4);
    // typed 重序列化 round-trip：既有键不丢（键仍在）。
    assert_eq!(raw["board"]["unlimited_mode"], false);

    // 未知嵌套键 loud 拒绝，错误信息列出允许键（含新键）。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.bogus", "value": true }),
    )
    .await
    .expect_err("未知 review 子键必须 loud 拒绝");
    assert!(
        err.contains("未知或不允许") && err.contains("review.max_turns"),
        "got: {err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// 停车场复活：tags 匹配、sweep 重试、⏸ 去重、
// 父单受阻联动、级联阻塞、无派发取消。

/// 独立 workspace 的离线 Cluster（不 start()，纯注册表/任务账本内存态；
/// peers.toml 落测试目录不污染源码树）。
#[cfg(feature = "cluster")]
fn offline_cluster(dir: &std::path::Path, node_id: &str) -> Arc<nemesis_cluster::cluster::Cluster> {
    Arc::new(nemesis_cluster::cluster::Cluster::with_workspace(
        nemesis_cluster::types::ClusterConfig {
            node_id: node_id.to_string(),
            bind_address: "127.0.0.1:0".into(),
            peers: vec![],
            node_name: String::new(),
        },
        dir.join("ws"),
    ))
}

/// 派发同步断言用的「哑对端」地址：进程内 loopback listener（永不 accept/
/// 响应，进程存活期常驻）。connect 在 OS backlog 即刻完成、ACK 永不到来
/// 派发 spawn 内的 send 挂在外层超时上，同步断言窗口内 claim 行保持
/// 在途（不可路由地址的 connect 失败快慢随主机路由环境漂移，竞态不可
/// 接受；自备端口不进固定端口表）。
#[cfg(feature = "cluster")]
fn silent_peer_addr() -> String {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind silent peer");
    let addr = listener.local_addr().expect("local addr");
    std::mem::forget(listener); // 常驻：close 会让后续 connect 立刻被拒
    format!("127.0.0.1:{}", addr.port())
}

/// 节点 → 哑对端地址的静态 [`PeerResolver`]（裸 `RpcClient::new()` 无
/// resolver，send 秒败 "peer unresolvable" → 回退路径抢跑——同步断言
/// 竞态；本解析器让 send 真解析到哑 listener，ACK 挂外层超时）。
#[cfg(feature = "cluster")]
struct TestStaticResolver {
    node_id: String,
    targets: std::collections::HashMap<String, String>,
}

#[cfg(feature = "cluster")]
impl nemesis_cluster::rpc::client::PeerResolver for TestStaticResolver {
    fn get_peer_info(&self, peer_id: &str) -> Option<(Vec<String>, u16, bool)> {
        self.targets
            .get(peer_id)
            .map(|a| (vec![a.clone()], 0, true))
    }
    fn get_local_interfaces(&self) -> Vec<nemesis_cluster::rpc::client::LocalNetworkInterface> {
        Vec::new()
    }
    fn get_node_id(&self) -> String {
        self.node_id.clone()
    }
}

/// 注入「可解析到哑对端」的 RPC client（map：节点 id → silent listener）。
#[cfg(feature = "cluster")]
fn inject_silent_peer_client(
    cluster: &nemesis_cluster::cluster::Cluster,
    targets: &[(&str, String)],
) {
    let client =
        nemesis_cluster::rpc::client::RpcClient::with_resolver(Arc::new(TestStaticResolver {
            node_id: cluster.node_id().to_string(),
            targets: targets
                .iter()
                .map(|(id, a)| (id.to_string(), a.clone()))
                .collect(),
        }));
    cluster.set_rpc_client(Arc::new(client));
}

#[cfg(feature = "cluster")]
fn planner_child(
    store: &Arc<BoardStore>,
    parent_id: i64,
    title: &str,
    tags: Vec<String>,
) -> nemesis_board::Issue {
    store
        .create_issue(nemesis_board::NewIssue {
            title: title.to_string(),
            parent_issue_id: Some(parent_id),
            required_tags: tags,
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: "planner".to_string(),
                origin_id: "NB-1".to_string(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap()
}

/// +：停车留痕去重 + 父单转受阻 + sweep 静默重试不刷评论。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn park_notice_dedup_parent_blocked_and_silent_sweep() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("park-dedup-block");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-1");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父".into(),
            ..Default::default()
        })
        .unwrap();
    let a = planner_child(&store, parent.id, "子A(planner)", vec![]);
    // 双档拍板：钉集群档——默认本地档自动波收 self 走本地面（注册表无
    // "local" 槽 = ⛔ 诚实失败），与本测试要验的「集群候选池空 = ⏸ 停车
    // + 去重 + sweep」是两条路。
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    // 手工单：无 origin 也无暂缓标记 → 不进 sweep 候选。
    let b = store
        .create_issue(nemesis_board::NewIssue {
            title: "子B(手工)".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();

    // 无匹配节点停车：⏸ 评论 + 父单 backlog → blocked。
    assert_eq!(
        super::dispatch_subissue_auto(&store, Some(&cluster), a.id, &actor, true).unwrap(),
        None
    );
    let notices = |id: i64| -> usize {
        store
            .list_comments(id)
            .unwrap()
            .iter()
            .filter(|c| c.content.contains("自动派发暂缓"))
            .count()
    };
    assert_eq!(notices(a.id), 1, "首次停车必须留痕");
    assert_eq!(notices(parent.id), 1, "父单受阻必须留痕");
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::Blocked,
        "整条链都在等节点 → 父单 blocked 显形"
    );

    // 去重：再次停车（notify=true）不堆叠同文案评论。
    super::dispatch_subissue_auto(&store, Some(&cluster), a.id, &actor, true).unwrap();
    assert_eq!(notices(a.id), 1, "同状态重复停车不得刷评论");
    assert_eq!(notices(parent.id), 1);

    // sweep 候选粗筛：planner 来源的 a 在列，手工 b 不在。
    let cands = store.list_dispatch_park_candidates().unwrap();
    assert!(cands.contains(&a.id), "planner 单必须是 sweep 候选");
    assert!(!cands.contains(&b.id), "无标记手工单不得进候选");

    // 静默重试：无匹配节点 → 派不出但零副作用（不刷评论不动父单）。
    let (cands, dispatched, failed) = super::sweep_parked_dispatches(&store, &cluster, &actor);
    assert_eq!(dispatched, 0);
    assert_eq!(failed, 0);
    assert!(cands >= 1);
    assert_eq!(notices(a.id), 1, "sweep 静默路径不得刷评论");
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::Blocked
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 金路径 + 标签匹配：节点带 tags 上线 → sweep 复活停车场单，
/// 父单 blocked → in_progress。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn sweep_redispatches_when_matching_tags_peer_appears() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("sweep-revive");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-2");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父".into(),
            ..Default::default()
        })
        .unwrap();
    let a = planner_child(&store, parent.id, "子A", vec!["python".to_string()]);
    // 双档拍板：钉集群档（本地档自动波收 self 走本地面 = ⛔ 失败路径，
    // 非本测试要验的「停车→tags 上线→sweep 复活」集群链）。
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    // 初始停车（空注册表）。
    super::dispatch_subissue_auto(&store, Some(&cluster), a.id, &actor, true).unwrap();
    assert_eq!(store.get_issue(a.id).unwrap().status, IssueStatus::Backlog);

    // 离线 Cluster 没有 RPC client（start() 才装）——派发核心需要它拿
    // fire-and-forget 发送句柄；注入空 client（对 127.0.0.1:19999 的
    // connect 失败走 spawn 内的 FAILED 终结，不影响本测试断言的同步面）。
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    // 节点带 tags=["python"] 上线（生产路径 = merge_real_node_info）。
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-py".into(),
        name: "PyWorker".into(),
        address: "127.0.0.1:19999".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec!["python".into()],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });

    let (cands, dispatched, failed) = super::sweep_parked_dispatches(&store, &cluster, &actor);
    assert_eq!(failed, 0, "匹配成功不得有失败：{cands} 候选");
    assert_eq!(dispatched, 1, "tags 匹配的停车单必须被 sweep 派出");
    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::InProgress,
        "派出后子单 in_progress"
    );
    assert!(
        store.has_active_dispatch(a.id).unwrap(),
        "派出后必须有在途派发记录"
    );
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::InProgress,
        "父单从 blocked 复活回 in_progress"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-：周期兜底 ticker 的 notify 路径——首次 sweep 停车即落 ⏸ 评论 +
/// 父单 blocked 显形（与直派路径同语义；此前 announce 路径静默，停车零
/// 反馈），重复 tick 去重不刷屏，匹配节点上线后 sweep 派出并解锁父单。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn periodic_sweep_notify_parks_with_notice_then_revives() {
    let dir = unique_dir("park-ticker-notify");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-ticker");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父".into(),
            ..Default::default()
        })
        .unwrap();
    let a = planner_child(&store, parent.id, "子A", vec!["rust".to_string()]);
    // 双档拍板：钉集群档（本地档自动波收 self 走本地面 = ⛔ 失败路径，
    // 非本测试要验的「ticker 停车→上线→sweep 复活」集群链）。
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    // ticker 首拍：无匹配节点 → 停车留痕（notify=true）。
    let (cands, dispatched, failed) =
        super::sweep_parked_dispatches_notify(&store, &cluster, &actor, true);
    assert_eq!(cands, 1);
    assert_eq!(dispatched, 0);
    assert_eq!(failed, 0);
    let notices = |id: i64| -> usize {
        store
            .list_comments(id)
            .unwrap()
            .iter()
            .filter(|c| c.content.contains("自动派发暂缓"))
            .count()
    };
    assert_eq!(notices(a.id), 1, "ticker 路径首次停车必须留痕");
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::Blocked,
        "整条链在等节点 → 父单 blocked 显形"
    );

    // 重复 tick：去重，不刷评论不动父单。
    let (cands, dispatched, failed) =
        super::sweep_parked_dispatches_notify(&store, &cluster, &actor, true);
    assert_eq!((cands, dispatched, failed), (1, 0, 0));
    assert_eq!(notices(a.id), 1, "重复 tick 不得刷评论");
    assert_eq!(notices(parent.id), 1);
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::Blocked
    );

    // 节点带 tags 上线 → sweep 派出 + 父单复活。
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-rs".into(),
        name: "RsWorker".into(),
        address: "127.0.0.1:19997".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec!["rust".into()],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    let (cands, dispatched, failed) =
        super::sweep_parked_dispatches_notify(&store, &cluster, &actor, true);
    assert_eq!(failed, 0);
    assert_eq!(dispatched, 1, "匹配节点上线后 ticker sweep 必须派出");
    assert_eq!(cands, 1);
    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::InProgress
    );
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::InProgress,
        "父单从 blocked 复活"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// +：无在途派发的单取消不再拒绝；落定联动父单收口。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn issue_cancel_without_dispatch_direct_terminal_and_parent_sync() {
    let dir = unique_dir("cancel-no-dispatch");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    // 固定世界形态：自装共享录制器钩子（钉共存面：钩子只在 all_done 臂
    // 触发收口评审；cancelled 缺口形态走停车等人，缺口评论照写）。
    let _ = set_parent_review_hook(parent_hook_recorder());
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父".into(),
            ..Default::default()
        })
        .unwrap();
    let a = store
        .create_issue(nemesis_board::NewIssue {
            title: "子A".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let out = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": a.id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["cancelled"], true);
    assert!(
        out.get("task_id").is_none() || out["task_id"].is_null(),
        "无派发取消不得编造 task_id"
    );
    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::Cancelled
    );
    // 父单联动：任一子单 cancelled → in_review + 缺口评论恒写（流程恢复
    // 后取消侧直接驱动级联落定单一出口；缺口形态停车等人，收口评审钩子
    // 只在 all_done 臂触发，此处不得命中）。
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview
    );
    // 缺口评论在场即钉死走的是缺口臂（恢复后缺口臂不触钩子；录制器
    // 跨测试共享不做负向断言）。
    assert!(
        store.list_comments(parent.id).unwrap().iter().any(|c| {
            c.content.contains("子任务存在未完成项")
                && c.content.contains(&format!("{}（cancelled）", a.number))
        }),
        "缺口形态必须写缺口评论（停车等人）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 依赖取消后 dependents 原本是永久死链（依赖闸只认 done）——处置链
/// 重设计批 2 反转（I1 环节不可抹除）：级联**阻塞**取代级联取消，死链
/// 以 Blocked + ⛔ 留痕显形，恢复通路畅通（reopen / status 回 todo）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn cancel_cascades_to_dependents() {
    let dir = unique_dir("cancel-cascade");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父".into(),
            ..Default::default()
        })
        .unwrap();
    let a = store
        .create_issue(nemesis_board::NewIssue {
            title: "子A".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let b = store
        .create_issue(nemesis_board::NewIssue {
            title: "子B".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let g = store
        .create_issue(nemesis_board::NewIssue {
            title: "孙G".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    store.set_issue_dependencies(b.id, &[a.id]).unwrap();
    store.set_issue_dependencies(g.id, &[b.id]).unwrap();
    // 终态单不被级联波及。
    let done = store
        .create_issue(nemesis_board::NewIssue {
            title: "已完成".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(done.id, IssueStatus::Done, &actor)
        .unwrap();

    // 无在途派发直接取消 a → b、g 级联阻塞（批 2 反转：环节不可抹除）。
    let out = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": a.id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["cancelled"], true);

    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::Cancelled
    );
    assert_eq!(
        store.get_issue(b.id).unwrap().status,
        IssueStatus::Blocked,
        "直接依赖必须级联阻塞（不再级联取消）"
    );
    assert_eq!(
        store.get_issue(g.id).unwrap().status,
        IssueStatus::Blocked,
        "传递依赖（孙单）必须级联阻塞"
    );
    assert_eq!(
        store.get_issue(done.id).unwrap().status,
        IssueStatus::Done,
        "终态单不被级联波及"
    );
    for id in [b.id, g.id] {
        assert!(
            store
                .list_comments(id)
                .unwrap()
                .iter()
                .any(|c| c.content.contains("阻塞等待恢复")),
            "级联阻塞单必须 ⛔ 留痕"
        );
    }
    // cancel 响应体必须披露级联清单（不再无声）。
    let cascaded: Vec<&str> = out["cascade_blocked"]
        .as_array()
        .expect("响应必须带 cascade_blocked 数组")
        .iter()
        .map(|v| v.as_str().expect("级联清单元素应为编号字符串"))
        .collect();
    assert_eq!(cascaded.len(), 2, "恰好 b、g 两单被连带：{cascaded:?}");
    assert!(cascaded.contains(&b.number.as_str()), "{cascaded:?}");
    assert!(cascaded.contains(&g.number.as_str()), "{cascaded:?}");

    // ④ 恢复通路：a（cancelled）走 issue.reopen 回 backlog；b/g（blocked）
    // 走 issue.status 回 todo（状态机合法边，挑战恢复链先例；reopen 只收
    // cancelled——两条通路各归其位，均落审计评论）。恢复后依赖闸重算
    //（b 依赖 a——a 已复活为 backlog 非 done，b 保持待派不被派出）。
    {
        let out = dispatch(&ctx, "issue.reopen", serde_json::json!({ "id": a.id }))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out["reopened"], true);
        let issue = store.get_issue(a.id).unwrap();
        assert_eq!(issue.status, IssueStatus::Backlog);
        assert!(
            store
                .list_comments(a.id)
                .unwrap()
                .iter()
                .any(|c| c.ctype == nemesis_board::CommentType::System
                    && c.content.contains("reopen")),
            "reopen 必须落系统审计评论"
        );
    }
    for id in [b.id, g.id] {
        dispatch(
            &ctx,
            "issue.status",
            serde_json::json!({ "id": id, "status": "todo" }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(store.get_issue(id).unwrap().status, IssueStatus::Todo);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// F-：cancel **父单**必须经父子边级联阻塞子单（批 2 反转：环节不可
/// 抹除）——planner 拆解的依赖边是兄弟链、从不指向父单，只走依赖边
/// 则父单取消恒零级联（真实 UAT 事故：三子单僵尸 backlog + 补派触发
/// 器还会继续派它们空烧 token）。子单以 Blocked + ⛔ 留痕显形，恢复
/// 通路畅通（issue.status 回 todo）。在途派发的子单连带终结派发行
/// （竞态守卫赢），披露清单含全部子单。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn cancel_parent_cascades_children_via_parent_edge() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("cancel-parent-cascade");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let parent = no_parent(&store);
    // 三子单只有 parent_issue_id 关联（真实夹具：零依赖边）。
    let c1 = planner_child(&store, parent, "子甲", vec![]);
    let c2 = planner_child(&store, parent, "子乙", vec![]);
    let c3 = planner_child(&store, parent, "子丙", vec![]);

    // 前置：子乙有在途派发（在线 peer 派出——对应真实 UAT 的 worker 执行中）。
    // 双档拍板：子乙钉集群档（默认本地档自动波收 self 走本地面，与本
    // 测试要验的「集群派出后在途派发连带终结」是两条路）。
    store
        .set_issue_execution(c2.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    let cluster = offline_cluster(&dir, "coord-pc1");
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-w1".into(),
        name: "W1".into(),
        address: "127.0.0.1:19996".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Full, None)),
        &store,
        Some(&cluster),
        c2.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(
        store.has_active_dispatch(c2.id).unwrap(),
        "前置：子乙必须有在途派发"
    );

    let out = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": parent }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["cancelled"], true);
    assert_eq!(
        store.get_issue(parent).unwrap().status,
        IssueStatus::Cancelled
    );
    for (id, label) in [(c1.id, "子甲"), (c2.id, "子乙"), (c3.id, "子丙")] {
        assert_eq!(
            store.get_issue(id).unwrap().status,
            IssueStatus::Blocked,
            "{label} 必须随父单级联阻塞（不再级联取消）"
        );
        assert!(
            store
                .list_comments(id)
                .unwrap()
                .iter()
                .any(|c| c.content.contains("阻塞等待恢复")),
            "{label} 必须 ⛔ 留痕"
        );
    }
    assert!(
        !store.has_active_dispatch(c2.id).unwrap(),
        "子乙的在途派发必须连带终结（worker 不再空烧）"
    );
    let cascaded: Vec<&str> = out["cascade_blocked"]
        .as_array()
        .expect("响应必须披露级联清单")
        .iter()
        .map(|v| v.as_str().expect("级联清单元素应为编号"))
        .collect();
    assert_eq!(cascaded.len(), 3, "三子单全在披露清单：{cascaded:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// F- 派发侧闸：父单已取消的子单不再被派出（补派触发器/停车场
/// sweep 都过这道闸）——否则父单死后子单还会被派发空烧 token。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn dispatch_skips_children_of_cancelled_parent() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("dispatch-dead-parent");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-pc2");
    let parent = no_parent(&store);
    let child = planner_child(&store, parent, "子A", vec!["python".to_string()]);
    // 父单落 cancelled（直接终态：无在途派发不需要集群）。
    store
        .transition_issue(parent, IssueStatus::Cancelled, &actor)
        .unwrap();

    let out = super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Full, None)),
        &store,
        Some(&cluster),
        child.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(out.is_none(), "父单已取消的子单不得派出");
    assert_eq!(
        store.get_issue(child.id).unwrap().status,
        IssueStatus::Backlog
    );
    assert!(!store.has_active_dispatch(child.id).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

/// F- reopen 侧闸：父单已取消的子单不可单独复活（否则被派发闸拦成
/// 永久 backlog 僵尸）——先复活父单，再逐单复活子单。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn reopen_refuses_child_of_cancelled_parent() {
    let dir = unique_dir("reopen-dead-parent");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let parent = no_parent(&store);
    let child = planner_child(&store, parent, "子A", vec![]);
    store
        .transition_issue(child.id, IssueStatus::Cancelled, &actor)
        .unwrap();
    store
        .transition_issue(parent, IssueStatus::Cancelled, &actor)
        .unwrap();

    let err = dispatch(&ctx, "issue.reopen", serde_json::json!({ "id": child.id }))
        .await
        .unwrap_err();
    assert!(
        err.contains("请先 reopen 父单"),
        "必须诚实拒绝并指路：{err}"
    );
    // 先复活父单 → 子单 reopen 放行。
    dispatch(&ctx, "issue.reopen", serde_json::json!({ "id": parent }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store.get_issue(parent).unwrap().status,
        IssueStatus::Backlog
    );
    dispatch(&ctx, "issue.reopen", serde_json::json!({ "id": child.id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store.get_issue(child.id).unwrap().status,
        IssueStatus::Backlog
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// ④ reopen（发现④）：非法来源 loud 拒绝（todo/done 不可走
/// reopen），cancelled → backlog 走通且 has_active_dispatch 天然解锁
///（无在途派发记录），可直接重新 dispatch（此处验证表面契约：reopen 后
/// 再 cancel 不再被旧状态卡死）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn issue_reopen_rejects_non_cancelled_and_restores_dispatchability() {
    let dir = unique_dir("issue-reopen");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let a = store
        .create_issue(nemesis_board::NewIssue {
            title: "待复活".into(),
            ..Default::default()
        })
        .unwrap();

    // 非取消来源 loud 拒绝。
    let err = dispatch(&ctx, "issue.reopen", serde_json::json!({ "id": a.id }))
        .await
        .unwrap_err();
    assert!(err.contains("只有已取消"), "{err}");

    // cancelled → backlog。
    store
        .transition_issue(a.id, IssueStatus::Cancelled, &actor)
        .unwrap();
    let out = dispatch(&ctx, "issue.reopen", serde_json::json!({ "id": a.id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["reopened"], true);
    assert_eq!(out["issue"]["status"], "backlog");
    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::Backlog,
        "reopen 后单子回 backlog"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 收尾路径：受阻父单的子单全部落定（含取消）→ 先垫 in_progress 再
/// in_review（blocked→in_review 非法，垫底条件必须含 blocked）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn sync_parent_status_bumps_blocked_parent_before_review() {
    let dir = unique_dir("parent-blocked-bump");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let p = store
        .create_issue(nemesis_board::NewIssue {
            title: "受阻父单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(p.id, IssueStatus::Blocked, &actor)
        .unwrap();
    let c = store
        .create_issue(nemesis_board::NewIssue {
            title: "子".into(),
            parent_issue_id: Some(p.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(c.id, IssueStatus::Done, &actor)
        .unwrap();
    super::sync_parent_status(&store, p.id, &actor).unwrap();
    assert_eq!(
        store.get_issue(p.id).unwrap().status,
        IssueStatus::InReview,
        "blocked 父单全子落定必须经 in_progress 垫底进 in_review"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 停车场兜底派发开关（集群完备性加固）：dispatch_fallback /
// dispatch_fallback_target。无人匹配时任务必须能推进（用户裁决）。

/// 构造兜底档位配置（显式入参，测试不碰进程级全局 live config）。
#[cfg(feature = "cluster")]
fn fallback_cfg(
    mode: DispatchFallbackMode,
    target: Option<&str>,
) -> nemesis_config::BoardFlagConfig {
    nemesis_config::BoardFlagConfig {
        dispatch_fallback: mode,
        dispatch_fallback_target: target.map(str::to_string),
        ..Default::default()
    }
}

/// 无父单工具：直接建一个顶层单（planner 来源，进 sweep 候选集）。
#[cfg(feature = "cluster")]
fn no_parent(store: &Arc<BoardStore>) -> i64 {
    store
        .create_issue(nemesis_board::NewIssue {
            title: "父占位".into(),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: "planner".to_string(),
                origin_id: "NB-1".to_string(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap()
        .id
}

/// 开关关（默认）：无人匹配 → 原 ⏸ 停车语义原样保留（回归锚）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn fallback_off_parks_as_before() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("fallback-off");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-fb0");
    let parent = no_parent(&store);
    let a = planner_child(&store, parent, "子A", vec!["python".to_string()]);
    // 双档拍板：钉集群档（本地档自动波收 self 走本地面 = ⛔ 失败路径，
    // 非本测试要验的兜底阶梯）。
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    let out = super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Off, None)),
        &store,
        Some(&cluster),
        a.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(out.is_none(), "开关关不得兜底派出");
    assert_eq!(store.get_issue(a.id).unwrap().status, IssueStatus::Backlog);
    assert!(
        store
            .last_system_comment(a.id)
            .unwrap()
            .map(|c| c.contains("⏸"))
            .unwrap_or(false),
        "必须落 ⏸ 停车评论"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 开关开 + 无任何在线节点 → 仍诚实停车（兜底造不出客户端）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn fallback_on_but_no_peers_still_parks() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("fallback-no-peer");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-fb1");
    let parent = no_parent(&store);
    let a = planner_child(&store, parent, "子A", vec!["python".to_string()]);
    // 双档拍板：钉集群档（本地档自动波收 self 走本地面 = ⛔ 失败路径，
    // 非本测试要验的兜底阶梯）。
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    let out = super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Full, None)),
        &store,
        Some(&cluster),
        a.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(out.is_none(), "无在线节点不得凭空派发");
    assert_eq!(store.get_issue(a.id).unwrap().status, IssueStatus::Backlog);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Role 档（新默认）角色纪律保留：coordinator 单只有 worker 在线——④全
/// 松弛才能救的局诚实停车；Full 档同场景才兜底派出（三档化
/// 回归锚：默认不越 worker/coordinator 纪律）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn fallback_role_depth_keeps_role_discipline() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("fallback-role-depth");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-fb-rd");
    let parent = no_parent(&store);
    // coordinator 单：只有④（角色放开）能救。双档拍板：钉集群档
    // （本地档自动波收 self 走本地面 = ⛔ 失败路径，非兜底阶梯）。
    let c = store
        .create_issue(nemesis_board::NewIssue {
            title: "协调子单".into(),
            parent_issue_id: Some(parent),
            required_role: Some("coordinator".to_string()),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: "planner".to_string(),
                origin_id: "NB-1".to_string(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(c.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    // 上线一个 worker 节点（无任何标签/职能——只有④可达）。
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-w".into(),
        name: "W1".into(),
        address: "127.0.0.1:19997".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });

    // Role 档（新默认）：不越角色纪律 → 诚实停车 + ⏸ 评论。
    let out = super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Role, None)),
        &store,
        Some(&cluster),
        c.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(out.is_none(), "Role 档不得把 coordinator 单兜给 worker");
    assert_eq!(store.get_issue(c.id).unwrap().status, IssueStatus::Backlog);

    // Full 档：角色放开 → 兜底派出。
    let out = super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Full, None)),
        &store,
        Some(&cluster),
        c.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(out.is_some(), "Full 档应全松弛兜底派出");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 开关开 + 在线节点不带 python：松弛兜底派出 + ⚠ 评论留痕；父单不转
/// blocked（首派即走，blocked 联动只属于停车路径）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn fallback_dispatches_to_relaxed_online_peer() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("fallback-relaxed");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-fb2");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父".into(),
            ..Default::default()
        })
        .unwrap();
    let a = planner_child(&store, parent.id, "子A", vec!["python".to_string()]);
    // 双档拍板：钉集群档（本地档自动波收 self 走本地面 = ⛔ 失败路径，
    // 非本测试要验的松弛兜底链）。
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    // 上线节点不带 python（tags=["rust"]）——严格匹配必空。
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-rs".into(),
        name: "RsWorker".into(),
        address: "127.0.0.1:19998".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec!["rust".into()],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });

    let out = super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Full, None)),
        &store,
        Some(&cluster),
        a.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(out.is_some(), "兜底必须派出（任务做下去）");
    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::InProgress
    );
    assert!(store.has_active_dispatch(a.id).unwrap());
    let comments = store.list_comments(a.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains('⚠') && c.content.contains("node-rs")),
        "兜底派发必须落 ⚠ 评论并指明目标节点：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::InProgress,
        "父单随首派进 in_progress（不走 blocked）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 钉住目标：按 name 匹配在线节点派发；钉住的节点不在线 = 诚实停车。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn fallback_pinned_target_name_match_and_offline_honesty() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("fallback-pin");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-fb3");
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-alex".into(),
        name: "Alex".into(),
        address: "127.0.0.1:19997".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });

    // 钉住 name（大小写不敏感）→ 派给该节点。双档拍板：a/b 钉集群档
    // （本地档自动波收 self 走本地面 = ⛔ 失败路径，非钉住目标链）。
    let parent = no_parent(&store);
    let a = planner_child(&store, parent, "子A", vec!["python".to_string()]);
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    let out = super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Full, Some("alex"))),
        &store,
        Some(&cluster),
        a.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(out.is_some(), "钉住 name 命中在线节点必须派出");
    let dispatch = store
        .list_dispatches(a.id)
        .unwrap()
        .into_iter()
        .next()
        .expect("派出必须有派发记录");
    assert_eq!(dispatch.worker_id, "node-alex", "必须派给钉住的节点");

    // 钉住的节点不在线（另一节点在线也不换人）→ 停车。
    let b = planner_child(&store, parent, "子B", vec!["python".to_string()]);
    store
        .set_issue_execution(b.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    let out = super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Full, Some("Ghost"))),
        &store,
        Some(&cluster),
        b.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(out.is_none(), "钉住目标不在线必须诚实停车");
    assert_eq!(store.get_issue(b.id).unwrap().status, IssueStatus::Backlog);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 角色松弛次序：required_role=worker 的单在仅 coordinator 在线时全放开
/// 兜底仍能派出（任务做下去优先），且评论说明「全松弛」。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn fallback_role_relaxed_ordering() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("fallback-role");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-fb4");
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    // 仅 coordinator 对端在线。
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-co".into(),
        name: "CoPeer".into(),
        address: "127.0.0.1:19996".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Coordinator,
        category: "development".into(),
        capabilities: vec![],
        tags: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });

    let parent = no_parent(&store);
    let a = store
        .create_issue(nemesis_board::NewIssue {
            title: "子A".into(),
            parent_issue_id: Some(parent),
            required_role: Some("worker".to_string()),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: "planner".to_string(),
                origin_id: "NB-1".to_string(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    // 双档拍板：钉集群档（本地档自动波收 self 走本地面 = ⛔ 失败路径，
    // 非角色松弛次序链）。
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    let out = super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Full, None)),
        &store,
        Some(&cluster),
        a.id,
        &actor,
        true,
    )
    .unwrap();
    assert!(out.is_some(), "全松弛兜底必须派出");
    let comments = store.list_comments(a.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("全松弛")),
        "全松弛兜底必须留痕说明"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// sweep 携带同一兜底配置：存量停车单被兜底复活（announce 触发路径）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn fallback_sweep_revives_parked_issue() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("fallback-sweep");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-fb5");

    // 开关关时先停车。双档拍板：钉集群档（本地档自动波收 self 走本地
    // 面 = ⛔ 失败路径，非「停车→兜底 sweep 复活」链）。
    let parent = no_parent(&store);
    let a = planner_child(&store, parent, "子A", vec!["python".to_string()]);
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    super::dispatch_subissue_auto_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Off, None)),
        &store,
        Some(&cluster),
        a.id,
        &actor,
        true,
    )
    .unwrap();
    assert_eq!(store.get_issue(a.id).unwrap().status, IssueStatus::Backlog);

    // 节点上线（仍无 python）+ 开关打开 → sweep 兜底复活。
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-any".into(),
        name: "AnyWorker".into(),
        address: "127.0.0.1:19995".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "general".into(),
        capabilities: vec![],
        tags: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    let (cands, dispatched, failed) = super::sweep_parked_dispatches_with_config(
        Some(&fallback_cfg(DispatchFallbackMode::Full, None)),
        &store,
        &cluster,
        &actor,
        false,
    );
    assert_eq!(failed, 0);
    assert_eq!(dispatched, 1, "兜底开时 sweep 必须复活停车单");
    assert_eq!(cands, 1);
    assert_eq!(
        store.get_issue(a.id).unwrap().status,
        IssueStatus::InProgress
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 拓扑硬闸（双端真机根修）：远端目标 + file: 锚点 = 拒绝派发
// （被测 fn 本体 cluster-gated → 测试同守卫，无 feature 编译期消失）。
// B1.4 后可达性判定收编进 backend `supports_file_anchor`（本节点 id/名
// 谓词，cluster_backend 测试覆盖）——本面只测「可达性入参 × 锚点形态」
// 矩阵：reachable=false 模拟远端，reachable=true 模拟同 workspace 目标。

#[test]
#[cfg(feature = "cluster")]
fn remote_file_anchor_gate_rejects_remote_target() {
    let ac = "文件存在\n[CHECK] file:deploy_demo/index.html exists\n[CHECK] re:已创建";
    let reason =
        nemesis_workflow_core::dispatch::reject_remote_file_anchors(Some(ac), "Node-B", false)
            .expect("远端目标 + file: 锚点必须拒绝");
    assert!(reason.contains("拒绝派发"), "拒绝理由需说明闸门：{reason}");
    assert!(
        reason.contains("Node-B"),
        "拒绝理由需点名目标节点：{reason}"
    );
    assert!(
        reason.contains("file:deploy_demo/index.html exists"),
        "拒绝理由需回显锚点原文：{reason}"
    );
    assert!(
        reason.contains("re:"),
        "拒绝理由需给出 re: 修正建议：{reason}"
    );
}

#[test]
#[cfg(feature = "cluster")]
fn remote_file_anchor_gate_allows_content_regex_only() {
    let ac = "[CHECK] re:已创建 index[.]html\n普通语义验收行";
    assert!(
        nemesis_workflow_core::dispatch::reject_remote_file_anchors(Some(ac), "Node-B", false)
            .is_none(),
        "纯 re: 锚点跨节点安全，不得拦截"
    );
}

#[test]
#[cfg(feature = "cluster")]
fn remote_file_anchor_gate_allows_reachable_target() {
    let ac = "[CHECK] file:deploy_demo/index.html exists";
    // 可达目标（同 workspace）放行——不管 target 写的是 id 还是名称
    // （归属判定已收编进 backend supports_file_anchor）。
    assert!(
        nemesis_workflow_core::dispatch::reject_remote_file_anchors(Some(ac), "node-a-xyz", true)
            .is_none()
    );
    assert!(
        nemesis_workflow_core::dispatch::reject_remote_file_anchors(Some(ac), "Node-A", true)
            .is_none()
    );
    assert!(
        nemesis_workflow_core::dispatch::reject_remote_file_anchors(Some(ac), "node-a", true)
            .is_none()
    );
}

#[test]
#[cfg(feature = "cluster")]
fn remote_file_anchor_gate_no_criteria_or_no_file_anchor() {
    assert!(
        nemesis_workflow_core::dispatch::reject_remote_file_anchors(None, "Node-B", false)
            .is_none()
    );
    assert!(
        nemesis_workflow_core::dispatch::reject_remote_file_anchors(Some(""), "Node-B", false)
            .is_none()
    );
    // 混合形态：有 file: 就拦（file: 是误杀源，re: 不救）。
    let mixed = "[CHECK] re:交付完成\n[CHECK] file:info.txt contains:kangjinlong";
    assert!(
        nemesis_workflow_core::dispatch::reject_remote_file_anchors(Some(mixed), "Node-B", false)
            .is_some()
    );
}

#[test]
#[cfg(feature = "cluster")]
fn remote_file_anchor_gate_ignores_unsafe_path_anchors() {
    // 路径形态不安全的 file: 锚点（绝对路径）在 parse_anchors 已被拒收
    // （回落语义项 + 告警）——不触发派发闸（那是验收标准自身的毛病，
    // review 侧已有降级路径，不在派发面重复惩罚）。
    let ac = r"[CHECK] file:C:\evil\x exists";
    assert!(
        nemesis_workflow_core::dispatch::reject_remote_file_anchors(Some(ac), "Node-B", false)
            .is_none()
    );
}

// goal：board.project.progress 项目进度聚合
// （环节计数/卡点环节/逐单环节数据——实机验收=goal §四 T-obs-2/3/4）。

#[test]
fn test_project_progress_counts_stage_and_rows() {
    let dir = unique_dir("project-progress");
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    let actor = nemesis_board::Actor::admin("test-session");
    let project = store
        .create_project(
            "进度测试",
            "d",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    let new = |title: &str| nemesis_board::NewIssue {
        title: title.into(),
        project_id: Some(project.id),
        ..Default::default()
    };
    let done = store.create_issue(new("done 单")).unwrap();
    let review = store.create_issue(new("验收中单")).unwrap();
    let redo = store.create_issue(new("打回重做单")).unwrap();
    let running = store.create_issue(new("执行中单")).unwrap();
    let parked = store.create_issue(new("停车单")).unwrap();
    let _ready = store.create_issue(new("待派发单")).unwrap();
    let blocked = store.create_issue(new("受阻单")).unwrap();
    let cancelled = store.create_issue(new("取消单")).unwrap();

    // 各单推到目标状态（转移边均走 state_machine 合法路径）。
    store
        .transition_issue(done.id, nemesis_board::models::IssueStatus::Done, &actor)
        .unwrap();
    // 验收中：backlog → in_progress → in_review（backlog 无直达 in_review 边）。
    store
        .transition_issue(
            review.id,
            nemesis_board::models::IssueStatus::InProgress,
            &actor,
        )
        .unwrap();
    store
        .transition_issue(
            review.id,
            nemesis_board::models::IssueStatus::InReview,
            &actor,
        )
        .unwrap();
    // 打回重做：in_review → in_progress（合法边），且不插在途派发 → 待重派。
    store
        .transition_issue(
            redo.id,
            nemesis_board::models::IssueStatus::InProgress,
            &actor,
        )
        .unwrap();
    store
        .transition_issue(
            running.id,
            nemesis_board::models::IssueStatus::InProgress,
            &actor,
        )
        .unwrap();
    store
        .insert_dispatch("task-running", running.id, "node-x", &actor)
        .unwrap();
    // 停车：backlog + ⏸ 系统评论（PARK_NOTICE_MARK 同源，sweep 判定一致）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: parked.id,
            author: nemesis_board::Actor::system("board"),
            content: format!(
                "⏸ {}：当前在线节点无可匹配（角色/标签）",
                super::PARK_NOTICE_MARK
            ),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
    store
        .transition_issue(
            blocked.id,
            nemesis_board::models::IssueStatus::Blocked,
            &actor,
        )
        .unwrap();
    store
        .transition_issue(
            cancelled.id,
            nemesis_board::models::IssueStatus::Cancelled,
            &actor,
        )
        .unwrap();

    let out = super::project_progress(&store, project.id).unwrap();
    assert_eq!(out["total"], 8);
    let counts = &out["counts"];
    assert_eq!(counts["done"], 1);
    assert_eq!(counts["dispatched"], 1);
    assert_eq!(
        counts["in_progress"], 1,
        "打回重做（无在途）单计 in_progress"
    );
    assert_eq!(counts["in_review"], 1);
    assert_eq!(counts["parked"], 1);
    assert_eq!(counts["backlog"], 1);
    assert_eq!(counts["blocked"], 1);
    assert_eq!(counts["cancelled"], 1);
    // 卡点优先级：受阻 > 停车 > 执行中 > 待重派 > 验收中 > 待派发
    assert_eq!(out["stage"], "受阻");

    // 逐单环节（徽标数据源）
    let stage_of = |title: &str| -> String {
        out["issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["title"].as_str() == Some(title))
            .map(|r| r["stage"].as_str().unwrap().to_string())
            .unwrap_or_default()
    };
    assert_eq!(stage_of("done 单"), "已完成");
    assert_eq!(stage_of("验收中单"), "验收中");
    assert_eq!(stage_of("打回重做单"), "待重派");
    assert_eq!(stage_of("执行中单"), "执行中");
    assert_eq!(stage_of("停车单"), "已停车");
    assert_eq!(stage_of("待派发单"), "待派发");
    assert_eq!(stage_of("受阻单"), "受阻");
    assert_eq!(stage_of("取消单"), "已取消");
}

#[test]
fn test_project_progress_empty_and_stage_priority() {
    let dir = unique_dir("project-progress-empty");
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    let actor = nemesis_board::Actor::admin("test-session");
    let project = store
        .create_project(
            "空项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    // 空项目 → 未拆解
    let out = super::project_progress(&store, project.id).unwrap();
    assert_eq!(out["total"], 0);
    assert_eq!(out["stage"], "未拆解");

    // 卡点优先级：停车 > 执行中（混合场景 stage 取更靠前的卡点）
    let parked = store
        .create_issue(nemesis_board::NewIssue {
            title: "停车单".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: parked.id,
            author: nemesis_board::Actor::system("board"),
            content: format!("⏸ {}：无可匹配", super::PARK_NOTICE_MARK),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
    let running = store
        .create_issue(nemesis_board::NewIssue {
            title: "执行中单".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(
            running.id,
            nemesis_board::models::IssueStatus::InProgress,
            &actor,
        )
        .unwrap();
    store
        .insert_dispatch("task-prio", running.id, "node-x", &actor)
        .unwrap();

    let out = super::project_progress(&store, project.id).unwrap();
    assert_eq!(out["stage"], "停车待恢复");
}

// goal：派发准入控制（worker_max_inflight）纯函数判定。
// （自动链集成路径由 cluster-uat 双 worker 场景覆盖——本处钉判定语义。）

#[test]
fn test_inflight_full_semantics() {
    let mut load = std::collections::HashMap::new();
    load.insert("node-x".to_string(), 1usize);
    load.insert("node-y".to_string(), 3usize);

    // cap=1：node-x 在途 1 ≥ 1 = 满；node-y 在途 3 同样满；node-z 不在
    // load（0 在途）= 不满。
    assert!(super::inflight_full(&load, "node-x", 1));
    assert!(super::inflight_full(&load, "node-y", 1));
    assert!(!super::inflight_full(&load, "node-z", 1));

    // cap=0 = 不限（旧行为）：再满也不拦。
    assert!(!super::inflight_full(&load, "node-x", 0));

    // cap=3：node-y 恰好触顶。
    assert!(super::inflight_full(&load, "node-y", 3));

    // cap 负数防御 = 视同不限（构造期已过滤，此处双保险）。
    assert!(!super::inflight_full(&load, "node-x", -1));
}

// goal：标签授予台账（board_meta granted_tags）。

#[test]
fn test_grant_tags_to_node_store() {
    let dir = unique_dir("grant-tags");
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");

    // 首次授予：python + web。
    let g1 = store
        .grant_tags_to_node("node-b", &["python".to_string(), "web".to_string()])
        .unwrap();
    assert_eq!(g1, vec!["python", "web"]);

    // 重复授予 → 不重复（返回空）。
    let g2 = store
        .grant_tags_to_node("node-b", &["python".to_string()])
        .unwrap();
    assert!(g2.is_empty());

    // 台账查询：node_id → tags。
    let map = store.granted_tags_map().unwrap();
    assert_eq!(
        map.get("node-b").unwrap(),
        &vec!["python".to_string(), "web".to_string()]
    );
}

// goal 回归：running 态派发的终结与在途判定（卡死类回归防线）。

#[test]
fn test_running_dispatch_lifecycle() {
    let dir = unique_dir("running-dispatch");
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    let actor = nemesis_board::Actor::admin("test-session");
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "t".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("tk-r1", issue.id, "node-x", &actor)
        .unwrap();

    // 在途判定：dispatched 与 running 都算在途。
    assert!(store.has_active_dispatch(issue.id).unwrap());

    // 出队开跑上报 → running。
    assert!(store.mark_dispatch_running("tk-r1", "node-x").unwrap());
    // 重复上报 → false（已非 dispatched）。
    assert!(!store.mark_dispatch_running("tk-r1", "node-x").unwrap());
    assert!(
        store.has_active_dispatch(issue.id).unwrap(),
        "running 也算在途"
    );

    // finish：running → done 可终结。
    assert!(store.finish_dispatch("tk-r1", "done").unwrap());
    assert!(
        !store.has_active_dispatch(issue.id).unwrap(),
        "终结后不再在途"
    );
}

// × 身份归一化回归：auto 派发 target 必须在闸之前
// 归一化为节点 id——人工指派给 peer 名（"Alex"）时，负载表（键=账本
// worker_id，归一化后全为节点 id）按名字查不到 = 闸失效 + 账本/上报身份
// 分裂（task.started / delivery.files 校验永假）。

#[cfg(feature = "cluster")]
#[tokio::test]
async fn inflight_gate_hits_canonical_worker_id_for_named_assignee() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("inflight-canonical");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-1");
    cluster.register_node(nemesis_cluster::types::ExtendedNodeInfo {
        base: nemesis_types::cluster::NodeInfo {
            id: "node-alex-1".into(),
            name: "Alex".into(),
            role: NodeRole::Worker,
            address: "10.0.0.2:9000".into(),
            category: "development".into(),
            last_seen: chrono::Local::now().to_rfc3339(),
        },
        status: nemesis_cluster::types::NodeStatus::Online,
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });

    // 占满 node-alex-1 的 slot：在途派发账本形态 = 节点 id（归一化后唯一形态）。
    let occupied = store
        .create_issue(nemesis_board::NewIssue {
            title: "占槽单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("tk-full", occupied.id, "node-alex-1", &actor)
        .unwrap();

    // 待派单：人工指派给 peer 名（非节点 id）。双档拍板：钉集群档——
    // 本地档 + 非本地词显式指派在档位预检就被 loud 拒（档位冲突），
    // 负载闸归一化链路属集群档。
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "名字指派单".into(),
            assignee: Some(nemesis_board::AssignmentType::Worker),
            assignee_id: Some("Alex".into()),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    let cfg = nemesis_config::BoardFlagConfig {
        worker_max_inflight: 1,
        ..Default::default()
    };
    let out = dispatch_subissue_auto_with_config(
        Some(&cfg),
        &store,
        Some(&cluster),
        issue.id,
        &actor,
        true,
    );
    assert!(
        matches!(out, Ok(None)),
        "peer 名指派必须经归一化命中负载表（node-alex-1 在途 1/1）→ 满仓停车"
    );
    // 停车评论按节点 id 留痕（身份口径统一）。
    let c = store
        .last_system_comment(issue.id)
        .unwrap()
        .expect("⏸ 评论必须落");
    assert!(
        c.contains("在途派发已达上限") && c.contains("node-alex-1"),
        "评论应含 ⏸ 标记 + 节点 id 形态目标，got: {c}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// R-9 互斥释放波（T-sched-1 实机缺口）：同父两 planner
/// 子单声明同写路径（[TOUCH] shared/a.txt）——冲突单静默延后留 backlog；
/// 冲突派发落定（finish_dispatch DONE，对应写回 settled=true）后，
/// sweep_parked_dispatches 必须把延后单承接派出。守卫「稳态集群冲突落定
/// 触发重估波」链路（gateway 回调点释放波的本体逻辑）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn mutex_deferred_single_dispatches_after_conflict_settles() {
    use nemesis_board::models::IssueStatus as St;
    use nemesis_board::models::dispatch_state;

    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸）——
    // 按模块约定串行持锁 + 开场清残留（此前漏锁，与 ua 停车档案测试并行
    // 是潜在互踩面）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("mutex-release-wave");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-mutex");

    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父".into(),
            ..Default::default()
        })
        .unwrap();
    // 两 planner 子单声明同写路径（互斥对）；ac 里另含 [TOUCH] 行。
    let mk_child = |title: &str| {
        store
            .create_issue(nemesis_board::NewIssue {
                title: title.to_string(),
                parent_issue_id: Some(parent.id),
                acceptance_criteria: Some("回复包含：完成\n[TOUCH] shared/a.txt".to_string()),
                origin: Some(nemesis_board::TaskOrigin {
                    origin_type: "planner".to_string(),
                    origin_id: "NB-1".to_string(),
                    origin_meta: Default::default(),
                }),
                ..Default::default()
            })
            .unwrap()
    };
    let sub_a = mk_child("子A：写共享文件");
    let sub_b = mk_child("子B：同路径后写");
    // 双档拍板：两张都钉集群档（默认本地档自动波收 self 走本地面 =
    // ⛔ 失败路径，非「R-9 互斥延后→释放波承接」集群链）。
    store
        .set_issue_execution(sub_a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    store
        .set_issue_execution(sub_b.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    // 离线 Cluster 注入空 RPC client + 单个 worker 上线。
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-w1".into(),
        name: "W1".into(),
        address: "127.0.0.1:19999".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });

    // 子A 派出（在途）；子B 命中 R-9 互斥闸 → 静默延后留 backlog。
    let d = super::dispatch_subissue_auto(&store, Some(&cluster), sub_a.id, &actor, true).unwrap();
    assert!(d.is_some(), "首个无冲突单必须派出");
    assert_eq!(store.get_issue(sub_a.id).unwrap().status, St::InProgress);
    let out =
        super::dispatch_subissue_auto(&store, Some(&cluster), sub_b.id, &actor, true).unwrap();
    assert!(out.is_none(), "同路径冲突单必须被 R-9 闸静默延后");
    assert_eq!(
        store.get_issue(sub_b.id).unwrap().status,
        St::Backlog,
        "延后单保持待派态（停车场候选）"
    );

    // 冲突派发落定（= 写回 settled=true 的 store 层效果）。
    let disp = store
        .get_active_dispatch(sub_a.id)
        .unwrap()
        .expect("子A 必须有在途派发");
    assert!(
        store
            .finish_dispatch(&disp.task_id, dispatch_state::DONE)
            .unwrap()
    );
    let _ = store.transition_issue(sub_a.id, St::Done, &actor);

    // 释放波：sweep 必须把延后的子B 承接派出。
    let (cands, dispatched, failed) = super::sweep_parked_dispatches(&store, &cluster, &actor);
    assert_eq!(failed, 0, "释放波不得有失败：{cands} 候选");
    assert_eq!(dispatched, 1, "互斥释放后延后单必须被重估派出");
    assert_eq!(store.get_issue(sub_b.id).unwrap().status, St::InProgress);
    assert!(
        store.has_active_dispatch(sub_b.id).unwrap(),
        "子B 必须有新的在途派发"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 匹配失败明细（goal 复核补齐）：match_failure_detail
// 纯函数直测（函数注释声称「单测直测」但首轮落地遗漏测试）+
// project_resume 无匹配候选附 match_detail（goal 顺序依赖条款）。

#[cfg(feature = "cluster")]
fn cand(id: &str, role: &str, tags: &[&str]) -> nemesis_board::PeerCandidate {
    nemesis_board::PeerCandidate {
        id: id.into(),
        name: id.into(),
        role: role.into(),
        tags: tags.iter().map(|s| s.to_string()).collect(),
        capabilities: vec![],
        professions: vec![],
        tier: None,
        runtime_backend: None,
    }
}

/// 仅 required_* 影响 detail 的最小 Issue（直接构造，钉住纯函数语义）。
#[cfg(feature = "cluster")]
fn bare_issue(role: Option<&str>, tags: &[&str]) -> nemesis_board::Issue {
    nemesis_board::Issue {
        id: 1,
        number: "NB-1".into(),
        title: "t".into(),
        description: String::new(),
        status: IssueStatus::Backlog,
        priority: priority::MEDIUM,
        assignee: None,
        assignee_id: None,
        creator: Actor::system("board"),
        parent_issue_id: None,
        project_id: None,
        due_date: None,
        hidden: false,
        position: 0,
        acceptance_criteria: None,
        origin: None,
        required_role: role.map(str::to_string),
        required_tags: tags.iter().map(|s| s.to_string()).collect(),
        required_profession: None,
        required_backend: None,
        required_capabilities: vec![],
        requires_evidence: false,
        quality: String::new(),
        unattended: None,
        milestone: false,
        execution: None,
        created_at: 0,
        updated_at: 0,
    }
}

#[cfg(feature = "cluster")]
#[test]
fn match_detail_reports_role_and_tag_gaps_per_candidate() {
    // BUG-20261226-049：标签面与决策面同构（交集非空）——本候选标签交集
    // 非空（web ∈ [rust,web]，决策面过闸），真实阻断只有角色，不得报缺标签。
    let d = super::match_failure_detail(
        &bare_issue(Some("worker"), &["rust", "web"]),
        &[cand("n1", "coordinator", &["web"])],
    );
    assert!(d.contains("✗"), "got: {d}");
    assert!(d.contains("role≠worker"), "got: {d}");
    assert!(!d.contains("缺标签"), "部分命中不得报缺标签：{d}");
    assert!(!d.contains("标签交集为空"), "got: {d}");

    // 全命中：✓ 且无「缺:」段。
    let d = super::match_failure_detail(
        &bare_issue(Some("worker"), &["rust"]),
        &[cand("n1", "worker", &["rust", "extra"])],
    );
    assert!(d.contains("✓") && !d.contains("缺:"), "got: {d}");

    // 角色词表外（如 "rust"）转 tags 语义（与 rank_dispatch_candidates
    // 同源归一）：零交集报「标签交集为空」而非 role≠。
    let d = super::match_failure_detail(
        &bare_issue(Some("rust"), &[]),
        &[cand("n1", "worker", &["web"])],
    );
    assert!(d.contains("标签交集为空"), "got: {d}");
    assert!(d.contains("仅有 web"), "got: {d}");
    assert!(!d.contains("role≠"), "got: {d}");

    // 多候选逐行分号连接，各自独立判定。
    let d = super::match_failure_detail(
        &bare_issue(None, &["rust"]),
        &[
            cand("n1", "worker", &["rust"]),
            cand("n2", "worker", &["web"]),
        ],
    );
    assert!(d.contains("；"), "got: {d}");
    assert!(d.contains("n1") && d.contains("n2"), "got: {d}");

    // 无在线候选。
    assert_eq!(
        super::match_failure_detail(&bare_issue(None, &[]), &[]),
        "无在线候选节点"
    );
}

/// BUG-20261115-001 回归锁：明细必须镜像 rank_peers 硬条件 6（backend
/// 闸 fail-closed）。真机 NB-3 事故形态 = planner 填 required_backend
/// 而节点未宣告 → 决策面全排除、旧明细五项全 ✓ 的矛盾停车评论。
#[cfg(feature = "cluster")]
#[test]
fn match_detail_mirrors_backend_gate() {
    // ① 未宣告（None）= fail-closed：报缺口并点名闸语义（不是 ✓）。
    let mut issue = bare_issue(Some("worker"), &[]);
    issue.required_backend = Some("process".into());
    let d = super::match_failure_detail(&issue, &[cand("n1", "worker", &[])]);
    assert!(d.contains("✗"), "未宣告必须报缺口：{d}");
    assert!(
        d.contains("未宣告 backend（需求 process"),
        "缺口要写明需求值与闸语义：{d}"
    );

    // ② 宣告不同值：报「宣告 ≠ 需求」。
    let mut c = cand("n1", "worker", &[]);
    c.runtime_backend = Some("vm".into());
    let d = super::match_failure_detail(&issue, &[c]);
    assert!(d.contains("backend vm≠process"), "got: {d}");

    // ③ 宣告命中（大小写不敏感，与 rank_peers 同源小写比对）：✓ 无缺。
    let mut c = cand("n1", "worker", &[]);
    c.runtime_backend = Some("Process".into());
    let mut issue_hi = bare_issue(Some("worker"), &[]);
    issue_hi.required_backend = Some("PROCESS".into());
    let d = super::match_failure_detail(&issue_hi, &[c]);
    assert!(d.contains("✓") && !d.contains("缺:"), "命中必须 ✓：{d}");
}

/// BUG-20261115-001 横扫：file: 锚点单的明细不得伪装成「无在线候选
/// 节点」（决策面拓扑闸把候选清空是刻意的，明细要如实说明拓扑约束）。
#[cfg(feature = "cluster")]
#[test]
fn match_detail_file_anchor_reports_topology_not_no_candidates() {
    let mut issue = bare_issue(Some("worker"), &[]);
    issue.acceptance_criteria = Some("[CHECK]file:report.txt exists\n".into());
    // 空候选（决策面拓扑闸清空后的形态）：报拓扑说明而非「无在线候选」。
    let d = super::match_failure_detail(&issue, &[]);
    assert!(d.contains("file: 类锚点"), "必须点名拓扑约束：{d}");
    assert!(d.contains("只能本节点执行"), "要写明只能本节点执行：{d}");
    assert_ne!(d, "无在线候选节点", "不得伪装成无在线节点：{d}");
}

/// FINDING B（BUG-20261123-021）三臂钉死：`list_children` 查询失败保守=
/// 有子单（父单，跳过恢复派发——不重复派）；Ok(空)=叶子单（放行）；
/// Ok(非空)=父单（跳过）。store 是具体类型无法注入故障，保守臂由纯
/// 函数单测钉住。
#[test]
fn has_children_conservative_treats_query_failure_as_parent() {
    assert!(
        super::plan::has_children_conservative::<()>(Err("db locked".into())),
        "查询失败必须保守=视为有子单（父单），不得落叶子恢复派发"
    );
    assert!(
        !super::plan::has_children_conservative(Ok(Vec::<()>::new())),
        "无子单=叶子单，恢复派发放行"
    );
    assert!(
        super::plan::has_children_conservative(Ok(vec![(), ()])),
        "有子单=父单，跳过恢复派发"
    );
}

/// ×D 接线：project_resume 无匹配候选在 dry_run 预览行与执行失败行附
/// `match_detail`；匹配成功行不附。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn project_resume_no_match_carries_b1_detail() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("resume-b1-detail");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "node-master");

    let project = store
        .create_project(
            "恢复明细",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let child = store
        .create_issue(nemesis_board::NewIssue {
            title: "无匹配子单".into(),
            project_id: Some(project.id),
            required_tags: vec!["rust".into()],
            ..Default::default()
        })
        .unwrap();

    // 离线集群：无任何候选 → dry_run 预览行附「无在线候选节点」明细。
    let out = super::project_resume(
        &store,
        &super::dispatch::matcher_candidates(&store, &cluster),
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        None,
        project.id,
        true,
        &actor,
    )
    .await
    .unwrap();
    let row = &out["candidates"][0];
    assert_eq!(row["issue_id"], child.id);
    assert_eq!(row["target"], "无匹配（兜底未开或无在线节点）");
    assert_eq!(row["match_detail"], "无在线候选节点");

    // 执行路径：失败行同样附明细。
    let out = super::project_resume(
        &store,
        &super::dispatch::matcher_candidates(&store, &cluster),
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        None,
        project.id,
        false,
        &actor,
    )
    .await
    .unwrap();
    assert_eq!(out["dispatched"], 0);
    assert_eq!(out["failed"][0]["match_detail"], "无在线候选节点");

    // 节点上线（生产路径 = merge_real_node_info）后：匹配成功行不再附
    // 明细，target 解析为节点 id。
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-rs".into(),
        name: "RsWorker".into(),
        address: "127.0.0.1:19999".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec!["rust".into()],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    let out = super::project_resume(
        &store,
        &super::dispatch::matcher_candidates(&store, &cluster),
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        None,
        project.id,
        true,
        &actor,
    )
    .await
    .unwrap();
    let row = &out["candidates"][0];
    assert_eq!(row["target"], "node-rs");
    assert!(
        row.get("match_detail").is_none(),
        "有匹配行不得附明细：{row}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 混源候选池接线回归锁（混源计划；冒烟 A 生产接线缺口）：候选池单一
/// 入口必须实现「集群在线节点 ∪（开关开）注册表非集群 backend declares()」。
/// 四臂：①缺省关 = 池恒等于在线节点投影（现网零变化——本地 backend 在场
/// 也不进池）；②开 = "self" 伪节点并入同池（并集不替换）；③status 问询
/// Err 的 backend 跳过（status 契约「Err = 合并跳过」）；④集群已宣告同 id
/// 不双计（首宣告者胜出，owner_backend_of_node 同语义）。
#[cfg(feature = "cluster")]
struct MixedPoolProbeBackend {
    nodes: Vec<(&'static str, &'static str)>,
    fail_status: bool,
}

#[cfg(feature = "cluster")]
impl crate::handlers::board::ExecutionBackend for MixedPoolProbeBackend {
    fn id(&self) -> &str {
        "mixed-pool-probe"
    }

    fn declares(&self) -> Vec<crate::handlers::board::BackendCandidate> {
        self.nodes
            .iter()
            .map(|(id, name)| crate::handlers::board::BackendCandidate {
                id: (*id).into(),
                name: (*name).into(),
                role: "worker".into(),
                tags: vec![],
                capabilities: vec![],
                professions: vec![],
                tier: None,
                runtime_backend: None,
            })
            .collect()
    }

    fn can_run(&self, _req: &crate::handlers::board::DispatchRequest) -> Result<bool, String> {
        Ok(false)
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        None
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        false
    }

    fn begin(&self, _req: &crate::handlers::board::DispatchRequest) -> Result<String, String> {
        Err("probe 不承接派发".into())
    }

    fn submit(
        &self,
        _task_id: &str,
        _req: crate::handlers::board::DispatchRequest,
    ) -> Result<crate::handlers::board::BackendAdmission, String> {
        Err("probe 不承接派发".into())
    }

    fn cancel(&self, _task_id: &str, _reason: &str) -> Result<bool, String> {
        Ok(false)
    }

    fn status(&self) -> Result<(), String> {
        if self.fail_status {
            Err("probe 未就绪".into())
        } else {
            Ok(())
        }
    }
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn matcher_candidates_mixed_pool_flag_gate() {
    // 注册表是进程级共享全局——全程持锁串行（BACKEND_REGISTRY_TEST_LOCK 纪律）。
    // 开场清场：任何前序测试中途死亡泄漏的注册（假执行体节点名等）都会
    // 污染本测试的池内容断言（回归实录 2026-11-30：fake_flow 旧版中途
    // panic 漏清场，fake-node 三个假节点泄进本测试的「开闸」池）。清场
    // 是防御性兜底——泄漏源头已由 fake_flow 的 RegistryCleanGuard 根修。
    let _serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    clear_execution_backends();
    let dir = unique_dir("mixed-pool");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let cluster = offline_cluster(&dir, "node-master");
    // 一个在线 worker 节点（生产路径 = merge_real_node_info，与
    // project_resume_no_match 测试同形态）。
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-rs".into(),
        name: "RsWorker".into(),
        address: "127.0.0.1:19998".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec!["rust".into()],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });

    // 本地 backend（declares "self"）在场注册——关闸也必须不进池。
    crate::handlers::board::register_execution_backend(Arc::new(MixedPoolProbeBackend {
        nodes: vec![("self", "本机")],
        fail_status: false,
    })
        as Arc<dyn crate::handlers::board::ExecutionBackend>);

    // ① 缺省关：池 = 在线节点投影，self 不进池（现网零变化）。
    let off = super::dispatch::matcher_candidates_with_flag(&store, &cluster, false);
    let ids: Vec<&str> = off.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["node-rs"],
        "关闸：本地 backend 在场也不进池：{ids:?}"
    );

    // ② 开：self 并入同池（并集不替换；granted-tags 合并链照常收尾）。
    let on = super::dispatch::matcher_candidates_with_flag(&store, &cluster, true);
    let mut ids: Vec<&str> = on.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec!["node-rs", "self"],
        "开闸：本地池并入同池匹配：{ids:?}"
    );

    // ③ status Err 的 backend 跳过（不进池，诚实停车优于发车撞墙）。
    crate::handlers::board::register_execution_backend(Arc::new(MixedPoolProbeBackend {
        nodes: vec![("node-neg", "NegNode")],
        fail_status: true,
    })
        as Arc<dyn crate::handlers::board::ExecutionBackend>);
    let neg = super::dispatch::matcher_candidates_with_flag(&store, &cluster, true);
    assert!(
        neg.iter().all(|c| c.id != "node-neg"),
        "status Err = 合并跳过：{neg:?}"
    );

    // ④ 同 backend status 恢复：declares 进池；集群已宣告同 id（node-rs）
    // 不双计；首宣告者胜出（保留集群投影真名）。
    crate::handlers::board::register_execution_backend(Arc::new(MixedPoolProbeBackend {
        nodes: vec![("node-neg", "NegNode"), ("node-rs", "DupNode")],
        fail_status: false,
    })
        as Arc<dyn crate::handlers::board::ExecutionBackend>);
    let ok = super::dispatch::matcher_candidates_with_flag(&store, &cluster, true);
    assert!(
        ok.iter().any(|c| c.id == "node-neg"),
        "status Ok 后进池：{ok:?}"
    );
    assert_eq!(
        ok.iter().filter(|c| c.id == "node-rs").count(),
        1,
        "集群同 id 不双计：{ok:?}"
    );
    assert_eq!(
        ok.iter()
            .find(|c| c.id == "node-rs")
            .map(|c| c.name.as_str()),
        Some("RsWorker"),
        "首宣告者胜出：保留集群投影真名"
    );

    // 清场：注册表整体清空（probe 与借槽的 local 注册一并退场——锁仍在
    // 持，并行测试解锁后见干净注册表；后续测试按需自愈重注册）。
    clear_execution_backends();

    let _ = std::fs::remove_dir_all(&dir);
}

// /：dispatch_issue_core 冲突冻结闸（派发单一入口唯一落点）

/// 冻结闸先于集群依赖校验：冻结项目的单**无论**有没有集群、有没有目标，
/// 一律诚实拒绝且错误指向 project.resume——不因「集群未运行」混淆语义。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_dispatch_issue_core_rejects_frozen_project() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("dispatch-frozen-gate");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let pid = store
        .create_project(
            "冻结闸项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    // 双档拍板：项目钉集群档——默认本地档 + 非本地词显式指派在档位
    // 预检就被 loud 拒（档位冲突），盖住本测试要钉的冻结/集群缺失语义。
    store
        .set_project_execution(pid, ExecutionTier::Cluster)
        .unwrap();
    let mut ni = nemesis_board::NewIssue {
        title: "冻结中的单".into(),
        ..Default::default()
    };
    ni.project_id = Some(pid);
    let issue = store.create_issue(ni).unwrap();

    // 冻结前：走到集群缺失报错（闸未拦）。
    let err =
        super::dispatch_issue_core(&store, None, issue.id, "node-b", &Actor::admin("t"), None)
            .unwrap_err();
    assert!(err.contains("集群未运行"), "闸未拦截时应报集群缺失：{err}");

    // 置冻结 → 拒绝且错误指明解冻路径。
    store.set_project_conflict_frozen(pid, true).unwrap();
    let err =
        super::dispatch_issue_core(&store, None, issue.id, "node-b", &Actor::admin("t"), None)
            .unwrap_err();
    assert!(err.contains("冲突冻结中"), "冻结闸必须拦：{err}");
    assert!(
        err.contains("project.resume"),
        "错误必须指向唯一解冻出口：{err}"
    );

    // 解冻 → 恢复正常校验链（回到集群缺失报错）。
    store.set_project_conflict_frozen(pid, false).unwrap();
    let err =
        super::dispatch_issue_core(&store, None, issue.id, "node-b", &Actor::admin("t"), None)
            .unwrap_err();
    assert!(err.contains("集群未运行"), "解冻后闸不再拦：{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

// BUG-②（事故）：挂有未确认计划的父单不可直接派发。
// ready（待确认）与 running（拆解进行中）都拦，错误指引确认或等 TTL；
// 过期计划不拦（TTL 惰性清理，派发闸自身 retain 同 plan.list 判据）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_dispatch_issue_core_rejects_issue_with_pending_plan() {
    // 本测试自己写 PLAN_CACHE/RUNNING_PLANS 进程级全局——与其他派发测试
    // 按 issue id 撞库（每 store 的 issue.id 都从 1 起），串行同纪律。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("dispatch-plan-guard");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "挂着计划的单".into(),
            ..Default::default()
        })
        .unwrap();
    // 双档拍板：钉集群档——默认本地档 + 非本地词显式指派在档位预检就被
    // loud 拒（档位冲突），盖住「过期计划不拦 → 走集群缺失报错」臂。
    store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &Actor::admin("t"))
        .unwrap();

    // ready 计划在缓存 → 拦截且错误带 plan id + 确认指引（先于集群
    // 缺失报错——具体指引优先于泛化报错）。
    seed_plan("plan-guard-1", issue.id, vec![sub("子单A", vec![])]);
    let err =
        super::dispatch_issue_core(&store, None, issue.id, "node-b", &Actor::admin("t"), None)
            .unwrap_err();
    assert!(err.contains("未确认的拆解计划"), "{err}");
    assert!(err.contains("待确认"), "{err}");
    assert!(
        err.contains("plan-guard-1"),
        "错误应带 plan id 便于定位：{err}"
    );
    assert!(err.contains("确认"), "{err}");

    // 计划过期 → 不拦（走集群缺失报错）。601s 回拨需 Instant 纪元余量；
    // 刚启动系统回拨不了 → 环境边界诚实跳过（同过期态断言纪律）。
    let Some(expired_at) = Instant::now()
        .checked_sub(super::PLAN_TTL)
        .and_then(|t| t.checked_sub(std::time::Duration::from_secs(1)))
    else {
        eprintln!("SKIP 计划过期断言：系统刚启动，Instant 纪元余量不足 601s");
        return;
    };
    {
        let mut cache = super::PLAN_CACHE.lock();
        if let Some(p) = cache.get_mut("plan-guard-1") {
            p.created_at = expired_at;
        }
    }
    let err =
        super::dispatch_issue_core(&store, None, issue.id, "node-b", &Actor::admin("t"), None)
            .unwrap_err();
    assert!(
        err.contains("集群未运行"),
        "过期计划不拦（TTL 惰性清理同 plan.list）：{err}"
    );

    // running（拆解进行中）也拦。
    super::PLAN_CACHE.lock().remove("plan-guard-1");
    super::RUNNING_PLANS.lock().insert(
        "plan-guard-2".to_string(),
        super::RunningPlan {
            issue_id: issue.id,
            started_at: Instant::now(),
            attempt: 1,
            phase: "planning",
        },
    );
    let err =
        super::dispatch_issue_core(&store, None, issue.id, "node-b", &Actor::admin("t"), None)
            .unwrap_err();
    assert!(err.contains("拆解进行中"), "{err}");

    // 清场（进程级共享注册表，防污染其他用例）。
    super::RUNNING_PLANS.lock().remove("plan-guard-2");
    let _ = std::fs::remove_dir_all(&dir);
}

// 派发即指派回填：dispatch_issue_core 单一入口回填 assignee

// （派发目标校验前置）：幽灵 target 在 API 层直接拒绝——
// 旧行为照单全收（dispatched=true）去 RPC 撞墙（真机行为分裂实证）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_dispatch_rejects_unknown_target_upfront() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("dispatch-ghost-target");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(
        nemesis_cluster::types::ClusterConfig::default(),
    ));
    // 注入空 client（rpc client 前置检查先于归一化拒绝
    // 裸 Cluster::new 会先撞「RPC client 未就绪」，走不到本测试要钉的
    // 「未知节点」臂；归一化拒绝发生在任何 send 之前，裸 client 足够）。
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "幽灵目标单".into(),
            ..Default::default()
        })
        .unwrap();
    // 双档拍板：钉集群档——默认本地档 + 非本地词显式指派在档位预检就被
    // loud 拒（档位冲突），盖住本测试要钉的「未知节点归一化拒绝」臂。
    store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &Actor::admin("t"))
        .unwrap();
    let err = super::dispatch_issue_core(
        &store,
        Some(&cluster),
        issue.id,
        "Ghost-Node-XYZ",
        &Actor::admin("t"),
        None,
    )
    .unwrap_err();
    assert!(err.contains("未知节点"), "{err}");
    let after = store.get_issue(issue.id).unwrap();
    assert_eq!(after.status, IssueStatus::Backlog, "不得被推进 in_progress");
    assert_eq!(after.assignee, None, "不得回填指派");
    assert!(
        store.list_dispatches(issue.id).unwrap().is_empty(),
        "不得留下派发行"
    );
}

/// 派发回填 assignee=worker/目标节点；换目标重派时同点位改指。注入可解析
/// 到哑对端的 client（connect 即刻完成、ACK 永不到来——spawn 内 send 挂在
/// 外层超时上，同步断言窗口内回退路径不触发）： rpc client 前置
/// 检查后，裸 `Cluster::new` 会在一切状态变更之前零副作用诚实拒绝——回填
/// 只在派发同步管线成功路径上观察（claim/状态转移/指派回填均在
/// submit_peer_chat 之后、fire-and-forget 发送之前落库）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_dispatch_backfills_assignee() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("dispatch-assignee-backfill");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(
        nemesis_cluster::types::ClusterConfig::default(),
    ));
    inject_silent_peer_client(
        &cluster,
        &[
            ("node-b", silent_peer_addr()),
            ("node-c", silent_peer_addr()),
        ],
    );
    // 派发目标校验前置：未知 target 在归一化处即被拒绝，
    // 本测试意图是回填点位（同步成功路径）——target 必须是注册表已知节点，
    // 且地址用哑对端（connect 即刻完成、ACK 永不到来，spawn 内 send 挂在
    // 外层超时上——同步断言窗口内回退路径不会触发）。
    cluster.register_node(nemesis_cluster::types::ExtendedNodeInfo {
        base: nemesis_cluster::types::NodeInfo {
            id: "node-b".into(),
            name: "Node-B".into(),
            role: nemesis_cluster::types::NodeRole::Worker,
            address: silent_peer_addr(),
            category: "development".into(),
            last_seen: chrono::Local::now().to_rfc3339(),
        },
        status: nemesis_cluster::types::NodeStatus::Online,
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    cluster.register_node(nemesis_cluster::types::ExtendedNodeInfo {
        base: nemesis_cluster::types::NodeInfo {
            id: "node-c".into(),
            name: "Node-C".into(),
            role: nemesis_cluster::types::NodeRole::Worker,
            address: silent_peer_addr(),
            category: "development".into(),
            last_seen: chrono::Local::now().to_rfc3339(),
        },
        status: nemesis_cluster::types::NodeStatus::Online,
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });

    // 未指派 → 派发给 node-b：同步管线全程成功（submit → 转移 → 回填 →
    // claim），连接失败留给 spawn 内异步终结，不影响同步断言。
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "回填指派的单".into(),
            ..Default::default()
        })
        .unwrap();
    // 双档拍板：钉集群档——默认本地档 + 非本地词显式指派在档位预检就被
    // loud 拒（档位冲突），回填点位归集群档派发管线。
    store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &Actor::admin("t"))
        .unwrap();
    super::dispatch_issue_core(
        &store,
        Some(&cluster),
        issue.id,
        "node-b",
        &Actor::admin("t"),
        None,
    )
    .unwrap();
    let after = store.get_issue(issue.id).unwrap();
    assert_eq!(
        after.assignee,
        Some(nemesis_board::assignment::AssignmentType::Worker)
    );
    assert_eq!(after.assignee_id.as_deref(), Some("node-b"));
    assert_eq!(
        after.status,
        nemesis_board::models::IssueStatus::InProgress,
        "回填发生在状态转移成功之后"
    );

    // 已显式指派 node-a → 派发 target=node-c：指派跟随实际派发目标改写
    //（换节点重派同款语义——目标变了字段必须跟上）。
    let issue2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "改指的单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(issue2.id, Some(ExecutionTier::Cluster), &Actor::admin("t"))
        .unwrap();
    store
        .assign_issue(
            issue2.id,
            Some(nemesis_board::assignment::AssignmentType::Worker),
            Some("node-a".into()),
            &Actor::admin("t"),
        )
        .unwrap();
    super::dispatch_issue_core(
        &store,
        Some(&cluster),
        issue2.id,
        "node-c",
        &Actor::admin("t"),
        None,
    )
    .unwrap();
    let after2 = store.get_issue(issue2.id).unwrap();
    assert_eq!(after2.assignee_id.as_deref(), Some("node-c"));

    let _ = std::fs::remove_dir_all(&dir);
}

// 看板项目档案：project.progress 档案完整性投影

#[test]
fn test_project_progress_projects_archive_integrity_projection() {
    let dir = unique_dir("project-progress-integrity");
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");

    // 未绑定档案目录 → archive_integrity=null（诚实缺省，前端隐藏徽章）。
    let bare = store
        .create_project(
            "无档案项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let out = super::project_progress(&store, bare.id).unwrap();
    assert!(
        out["archive_integrity"].is_null(),
        "未绑定目录应 null: {}",
        out["archive_integrity"]
    );
    assert_eq!(out["archive_missing_blocks"].as_array().unwrap().len(), 0);

    // 绑定目录 + manifest 带 missing_blocks → 投影浮出（单项目臂）。
    let archive = dir.join("archive-bound");
    nemesis_board::archive::ensure_scaffold(&archive, 0, "档案项目", "in_progress").unwrap();
    let mut manifest = nemesis_board::archive::read_manifest(&archive).unwrap();
    manifest.missing_blocks.push("NB-3:manifest".into());
    manifest.missing_blocks.push("NB-4:landed".into());
    nemesis_board::archive::write_manifest(&archive, &manifest).unwrap();
    let bound = store
        .create_project(
            "档案项目",
            "",
            None,
            "",
            "",
            Some(archive.to_str().unwrap()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let out = super::project_progress(&store, bound.id).unwrap();
    assert_eq!(out["archive_integrity"], "ok");
    let missing = out["archive_missing_blocks"].as_array().unwrap();
    assert_eq!(missing.len(), 2, "D6 缺失块应浮出到进度投影: {missing:?}");
    assert_eq!(missing[0], "NB-3:manifest");

    // 全项目摘要臂同投影（列表页 ⚠ 徽章数据源）。
    let all = super::project_progress_all(&store).unwrap();
    let rows = all["projects"].as_array().unwrap();
    let bound_row = rows
        .iter()
        .find(|r| r["project_id"].as_i64() == Some(bound.id))
        .unwrap();
    assert_eq!(bound_row["archive_missing_blocks"][1], "NB-4:landed");
    let bare_row = rows
        .iter()
        .find(|r| r["project_id"].as_i64() == Some(bare.id))
        .unwrap();
    assert!(bare_row["archive_integrity"].is_null());

    // manifest 被手删 → 诚实缺省（不臆造 ok）。
    std::fs::remove_file(archive.join("project.json")).unwrap();
    let out = super::project_progress(&store, bound.id).unwrap();
    assert!(out["archive_integrity"].is_null());

    let _ = std::fs::remove_dir_all(&dir);
}

// SAN-06/08 + EST（横扫加固）：子树闭包联动 / 级联穿终态 / estop 闸内核

/// SAN-06：联动沿祖先链向上传播，且穿过终态中间层——done 父单 A 之下的
/// 取消叶子不再对上层 P 冻结：A 保持终态 + 缺口评论显形，P 推 in_review。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_sync_parent_status_propagates_up_through_terminal() {
    let dir = unique_dir("sync-upward");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let actor = nemesis_board::Actor::admin("test");
    // 固定世界形态：自装共享录制器钩子（钉共存面：钩子只在 all_done 臂
    // 触发收口评审；cancelled 缺口形态走停车等人，缺口评论照写）。
    let _ = set_parent_review_hook(parent_hook_recorder());

    let p = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "顶层".into(),
            ..Default::default()
        })
        .unwrap();
    let a = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "中间层".into(),
            parent_issue_id: Some(p.id),
            ..Default::default()
        })
        .unwrap();
    let b = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "叶子".into(),
            parent_issue_id: Some(a.id),
            ..Default::default()
        })
        .unwrap();

    // A 走到终态 done；P 置 in_progress（非终态）；B 取消。
    for st in [
        IssueStatus::Todo,
        IssueStatus::InProgress,
        IssueStatus::InReview,
        IssueStatus::Done,
    ] {
        store.transition_issue(a.id, st, &actor).unwrap();
    }
    store
        .transition_issue(p.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(b.id, IssueStatus::Todo, &actor)
        .unwrap();
    store
        .transition_issue(b.id, IssueStatus::Cancelled, &actor)
        .unwrap();

    super::sync_parent_status(&store, a.id, &actor).unwrap();

    // 终态中间层不被推列，但缺口评论显形（SAN-06 冻结缺口不再沉默）。
    assert_eq!(store.get_issue(a.id).unwrap().status, IssueStatus::Done);
    let a_gap = store
        .list_comments(a.id)
        .unwrap()
        .iter()
        .any(|cm| cm.content.contains("子任务存在未完成项") && cm.content.contains(&b.number));
    assert!(a_gap, "done 父单之下取消叶子必须显形");

    // 上层 P 被继续重估：in_review + 缺口评论恒写（流程恢复后缺口形态
    // 停车等人，缺口臂不触钩子——评论在场即钉死臂向，录制器跨测试共享
    // 不做负向断言）。
    assert_eq!(store.get_issue(p.id).unwrap().status, IssueStatus::InReview);
    assert!(
        store
            .list_comments(p.id)
            .unwrap()
            .iter()
            .any(|cm| cm.content.contains("子任务存在未完成项") && cm.content.contains(&b.number)),
        "P 必须写缺口评论（缺口显形穿终态中间层，停车等人）"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// SAN-08：级联遍历穿过终态中间节点——done 子单之下的孙子单和依赖该
/// done 单的下游单都必须被级联阻塞（批 2 反转：环节不可抹除；旧手搓
/// BFS 在终态单上截断，死链从此不可）；终态单本身不动。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_cascade_blocks_through_terminal_middle_node() {
    let dir = unique_dir("cascade-terminal");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let actor = nemesis_board::Actor::admin("test");

    let r = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "根".into(),
            ..Default::default()
        })
        .unwrap();
    let c = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "子(done中间层)".into(),
            parent_issue_id: Some(r.id),
            ..Default::default()
        })
        .unwrap();
    let g = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "孙(隐藏死链)".into(),
            parent_issue_id: Some(c.id),
            ..Default::default()
        })
        .unwrap();
    let x = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "依赖根".into(),
            ..Default::default()
        })
        .unwrap();
    let y = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "依赖done子单".into(),
            ..Default::default()
        })
        .unwrap();
    store.set_issue_dependencies(x.id, &[r.id]).unwrap();
    store.set_issue_dependencies(y.id, &[c.id]).unwrap();

    // C 走到 done（终态中间层）；R 取消（store 层直落，随后走联动）。
    for st in [
        IssueStatus::Todo,
        IssueStatus::InProgress,
        IssueStatus::InReview,
        IssueStatus::Done,
    ] {
        store.transition_issue(c.id, st, &actor).unwrap();
    }
    store
        .transition_issue(r.id, IssueStatus::Todo, &actor)
        .unwrap();
    store
        .transition_issue(r.id, IssueStatus::Cancelled, &actor)
        .unwrap();

    let cascaded = super::on_issue_settled(&store, None, r.id, &actor);

    // 终态单不动；其下/其依赖的下游全部阻塞（不再取消——环节可恢复）。
    assert_eq!(store.get_issue(c.id).unwrap().status, IssueStatus::Done);
    for id in [g.id, x.id, y.id] {
        assert_eq!(
            store.get_issue(id).unwrap().status,
            IssueStatus::Blocked,
            "issue {id} 必须被穿终态级联阻塞"
        );
    }
    for num in [&g.number, &x.number, &y.number] {
        assert!(cascaded.contains(num), "cascaded 缺 {num}: {cascaded:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// 缺口快照实时化 + 挂起铃铛（mixed 悬挂语义层回归锁）：非终态父单已
/// in_review 时缺口评论随子树实态重写（旧防重语义「已在 in_review 不
/// 重复写」冻结在旧快照——实况 NB-51 评论列子单 in_review，实际已
/// cancelled）；含终局子单的挂起带站内通知；内容未变去重跳过（防刷屏，
/// 通知不重发）。注：纯在途子树（无 cancelled）sync 直接返回不动
/// （sync_one_parent 前置闸），父单黄字 in_review 必然伴随 cancelled
/// 在场——本测试全程保持 cancelled 在场。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_sync_parent_status_gap_snapshot_refreshes_with_bell_on_cancelled() {
    let dir = unique_dir("gap-snapshot-bell");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let actor = nemesis_board::Actor::admin("test");
    let _ = set_parent_review_hook(parent_hook_recorder());

    let mk = |title: &str, parent: Option<i64>| {
        store
            .create_issue(nemesis_board::models::NewIssue {
                title: title.into(),
                parent_issue_id: parent,
                ..Default::default()
            })
            .unwrap()
    };
    let p = mk("顶层", None);
    let a = mk("子A", Some(p.id)); // backlog（依赖闸未放行形态——实况 NB-58）
    let b = mk("子B", Some(p.id));
    store
        .transition_issue(p.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(b.id, IssueStatus::Cancelled, &actor)
        .unwrap();

    // 拍 1：any_cancelled 形态 → P 推 in_review + 缺口快照 + 铃铛。
    super::sync_parent_status(&store, p.id, &actor).unwrap();
    assert_eq!(store.get_issue(p.id).unwrap().status, IssueStatus::InReview);
    let gap_contents = || -> Vec<String> {
        store
            .list_comments(p.id)
            .unwrap()
            .iter()
            .filter(|cm| cm.content.contains("子任务存在未完成项"))
            .map(|cm| cm.content.clone())
            .collect()
    };
    let bell_count = || -> usize {
        store
            .list_notifications("admin", Some("admin"), false, 50)
            .unwrap()
            .iter()
            .filter(|n| {
                n.kind == nemesis_board::notification_kind::REMEDIATION_ALERT
                    && n.issue_id == Some(p.id)
            })
            .count()
    };
    let first = gap_contents();
    assert_eq!(first.len(), 1, "首拍必写一条缺口快照");
    assert!(
        first[0].contains(&a.number) && first[0].contains("backlog"),
        "首拍快照须反映 A 在途: {}",
        first[0]
    );
    assert_eq!(bell_count(), 1, "cancelled 在场的挂起必须响铃铛");

    // A 开工（快照变化源），拍 2：mixed 保持（非全终态 → 钩子不触发），
    // 快照必须随实态重写（旧语义冻结在 backlog）+ 铃铛再响。
    store
        .transition_issue(a.id, IssueStatus::InProgress, &actor)
        .unwrap();
    super::sync_parent_status(&store, p.id, &actor).unwrap();
    let second = gap_contents();
    assert_eq!(
        second.len(),
        2,
        "mixed 快照必须随实态重写（旧语义冻结）: {second:?}"
    );
    assert!(
        second
            .iter()
            .any(|c| c.contains(&a.number) && c.contains("in_progress")),
        "新快照须反映 A 已开工: {second:?}"
    );
    assert_eq!(bell_count(), 2, "内容变化补写须随铃再响");

    // 拍 3 同内容：去重跳过（防刷屏），通知不重发。
    super::sync_parent_status(&store, p.id, &actor).unwrap();
    assert_eq!(gap_contents().len(), 2, "内容未变必须去重跳过");
    assert_eq!(bell_count(), 2, "同内容重入不重发通知");

    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261112-113：级联留痕评论必须在转移成功后落盘——恒接在状态机
/// 自带的 status_change 评论之后。此前先斩后奏（评论先于 transition 写入），
/// 竞态输给 worker 完成（done 终态拒绝 blocked 转移）时，done 单上残留
/// 「已阻塞」谎言评论。批 2 反转后锁定 Blocked 形态（级联阻塞取代级联
/// 取消）。单线程确定性回归锁：成功路径上 ⛔ 评论必须出现在
/// status_change（"→ blocked"）之后（list_comments 按 id ASC = 插入序）；
/// 竞态失败路径（转移被终态拒绝）由此结构性零评论——无谎言可留。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn cascade_block_comment_lands_after_transition() {
    let dir = unique_dir("cascade-comment-order");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let actor = nemesis_board::Actor::admin("test");

    let r = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "根".into(),
            ..Default::default()
        })
        .unwrap();
    let b = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "子(级联阻塞)".into(),
            parent_issue_id: Some(r.id),
            ..Default::default()
        })
        .unwrap();

    store
        .transition_issue(r.id, IssueStatus::Cancelled, &actor)
        .unwrap();

    let cascaded = super::cascade_block_dependents(&store, None, r.id, &actor);
    assert_eq!(cascaded, vec![b.number.clone()], "子单必须被级联阻塞");
    assert_eq!(store.get_issue(b.id).unwrap().status, IssueStatus::Blocked);

    // 顺序锁：⛔ 留痕必须晚于 status_change 评论（转移成功后才落盘）。
    let comments = store.list_comments(b.id).unwrap();
    let status_change_pos = comments
        .iter()
        .position(|c| c.ctype == nemesis_board::CommentType::StatusChange)
        .expect("转移必须自带 status_change 评论");
    let cascade_pos = comments
        .iter()
        .position(|c| c.content.contains("阻塞等待恢复"))
        .expect("级联单必须 ⛔ 留痕");
    assert!(
        cascade_pos > status_change_pos,
        "⛔ 留痕必须落在转移成功之后（status_change 之后）——先斩后奏即红"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// EST 闸判定可测内核：未装配/已释放 = 不冻结（等价旧行为），engaged =
/// 冻结；文案含释放指引。BOARD_ESTOP 全局槽的 engaged 态不在单测内联
/// 装配（OnceLock 进程级，与并行派发测试互踩）——接线由 gateway 装配点
/// 保证（BASELINE_PUSHER 同款先例）。B2.2 探针化后判定面走
/// AgentEstopProbe 适配器（EstopState 不实现核心 trait——孤儿规则 newtype）。
#[test]
fn test_estop_dispatch_frozen_pure_helper() {
    assert!(!super::estop_dispatch_frozen(None), "未装配 = 不冻结");
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    let probe = super::AgentEstopProbe(estop.clone());
    assert!(
        !super::estop_dispatch_frozen(Some(&probe)),
        "released = 不冻结"
    );
    estop.trigger();
    assert!(super::estop_dispatch_frozen(Some(&probe)), "engaged = 冻结");
    estop.release();
    assert!(!super::estop_dispatch_frozen(Some(&probe)), "释放后恢复");
    let err = super::estop_frozen_error();
    assert!(err.contains("estop") && err.contains("release"), "{err}");
}

// ===========================================================================
// AGT 覆盖率批次：board.rs miss 收口。
// 纯函数臂 / 钩子装配 / project_progress 环节矩阵 / config.set 全键 /
// audit 族 / autopilot cron 装配与同步。派发与 plan 链见附录二。
// ===========================================================================

/// AGT：可注入 cron/cluster/agent_loop 的 ctx 构造器（复制 make_ctx_with_service
/// 的 AppState 字面并参数化三个槽位；board service 必给）。
#[cfg(feature = "cluster")]
fn agt_make_ctx_ex(
    dir: &std::path::Path,
    service: nemesis_board::BoardService,
    cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    agent_loop: Option<Arc<nemesis_agent::r#loop::AgentLoop>>,
    cron: Option<Arc<std::sync::Mutex<nemesis_cron::CronService>>>,
) -> RequestContext {
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(dir.to_string_lossy().to_string()),
        home: Some(dir.to_string_lossy().to_string()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(agent_loop)),
        cluster,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron,
        board: Some(service),
    });
    RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: Some(dir.to_string_lossy().to_string()),
        home: Some(dir.to_string_lossy().to_string()),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

// 附录一：纯函数与校验臂 ---

#[test]
fn agt_assignee_pairing_sanitize_and_filter_arms() {
    // (None, Some) 臂：assignee_id 单独出现 → 成对拒绝（59）
    let err = build_new_issue(
        &serde_json::json!({ "title": "t", "assignee_id": "w1" }),
        Actor::admin("s"),
    )
    .unwrap_err();
    assert!(err.contains("必须成对提供"), "{err}");

    // sanitize_filename：控制字符（77）/ 超长（80）/ 目录穿越取基本名
    assert!(sanitize_filename("bad\u{7}name").is_err());
    let long = "x".repeat(201);
    assert!(sanitize_filename(&long).is_err());
    assert_eq!(sanitize_filename("a/b\\..\\最终.md").unwrap(), "最终.md");
    assert!(sanitize_filename("..").is_err());

    // build_filter：未知 status（116）/ assignee 过滤（119）/ priority（125）
    let err = build_filter(&serde_json::json!({ "status": "不存在的状态" })).unwrap_err();
    assert!(err.contains("未知 status"), "{err}");
    let f = build_filter(&serde_json::json!({
        "assignee_type": "worker", "assignee_id": "w9", "priority": 2
    }))
    .unwrap();
    assert!(f.assignee.is_some());
    assert_eq!(f.priority, Some(2));
    // include 旗标臂：缺省排除（true）→ 显式放行（false）
    let f2 = build_filter(&serde_json::json!({})).unwrap();
    assert!(f2.exclude_archived_projects && f2.exclude_cancelled && f2.exclude_hidden);
    let f3 = build_filter(
        &serde_json::json!({ "include_archived_projects": true, "include_cancelled": true }),
    )
    .unwrap();
    assert!(!f3.exclude_archived_projects && !f3.exclude_cancelled);

    // build_new_issue：成对 assignee 落字段（178-179）+ origin（182-185）
    let ni = build_new_issue(
        &serde_json::json!({
            "title": "t", "priority": 1, "assignee_type": "manager_self", "assignee_id": "me",
            "origin_type": "claw", "origin_id": "origin-7"
        }),
        Actor::admin("s"),
    )
    .unwrap();
    assert_eq!(ni.assignee, Some(AssignmentType::ManagerSelf));
    assert_eq!(ni.assignee_id.as_deref(), Some("me"));
    assert_eq!(ni.priority, 1);
    let origin = ni.origin.expect("origin 应落字段");
    assert_eq!(origin.origin_type, "claw");
    assert_eq!(origin.origin_id, "origin-7");
}

#[cfg(feature = "cluster")]
#[test]
fn agt_dispatch_prompt_renders_all_optional_sections() {
    let dir = unique_dir("agt-prompt");
    let store = store_of(&make_ctx_with_board(&dir));
    // 契约更新（根修）：store 创建时自动生成 AC——要测
    // None 臂（兜底文案 231-232）必须显式抹掉生成值，模拟存量缺 AC 单。
    let mut issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "提示词装配单".into(),
            description: "  ".into(), // 空白背景 → 「（未提供）」臂（225）
            ..Default::default()
        })
        .unwrap();
    issue.acceptance_criteria = None;
    // 验收标准 None → 兜底文案（231-232）；assets/experience/feedback 全 Some（247/252/236-243）
    let p = nemesis_workflow_core::dispatch::build_dispatch_prompt(
        &issue,
        Some("## 任务资产\nASSET-SECTION"),
        Some("上轮差距：缺测试"),
        Some("## 团队经验\nEXP-SECTION"),
        None,
        None,
    );
    assert!(p.contains("（未提供）"), "{p}");
    assert!(p.contains("完成判据以背景描述为准"), "{p}");
    assert!(p.contains("上轮验收意见") && p.contains("缺测试"), "{p}");
    assert!(p.contains("ASSET-SECTION"), "{p}");
    assert!(p.contains("EXP-SECTION"), "{p}");
    assert!(p.contains("汇报格式"), "{p}");
    // 有验收标准 + 全 None → 走原文臂（231 Some 臂）且无附加段
    let issue2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "带验收".into(),
            acceptance_criteria: Some("必须包含回归测试".into()),
            ..Default::default()
        })
        .unwrap();
    let p2 = nemesis_workflow_core::dispatch::build_dispatch_prompt(
        &issue2, None, None, None, None, None,
    );
    assert!(p2.contains("必须包含回归测试"), "{p2}");
    assert!(!p2.contains("上轮验收意见"), "{p2}");
    let _ = std::fs::remove_dir_all(&dir);
}

// 重派轮次段 + 循环升级契约 ----------

#[cfg(feature = "cluster")]
#[test]
fn dispatch_prompt_renders_redispatch_round_and_loop_marker_contract() {
    let dir = std::env::temp_dir().join(format!("nmb-web-bd-pr5-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store =
        std::sync::Arc::new(nemesis_board::BoardStore::open(&dir.join("b.db"), "NB").unwrap());
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "提示词装配单PR5".into(),
            ..Default::default()
        })
        .unwrap();

    // 首派（attempt=None）：不渲染重派段（prompt 字节与历史一致）。
    let first = nemesis_workflow_core::dispatch::build_dispatch_prompt(
        &issue, None, None, None, None, None,
    );
    assert!(!first.contains("重派轮次"), "{first}");
    assert!(!first.contains("REDISPATCH_LOOP"), "{first}");

    // 第 3 次派发（第 2 次重派）：渲染轮次段 + 循环升级契约。
    let third = nemesis_workflow_core::dispatch::build_dispatch_prompt(
        &issue,
        None,
        None,
        None,
        Some(3),
        None,
    );
    assert!(third.contains("重派轮次（第 3 次派发）"), "{third}");
    assert!(third.contains("此前已被派发 2 次"), "{third}");
    assert!(third.contains("REDISPATCH_LOOP:"), "{third}");
    assert!(third.contains("升级通道"), "{third}");
    assert!(third.contains("已尝试方案清单"), "{third}");
    let _ = std::fs::remove_dir_all(&dir);
}

// R2 锚点契约块（NB-6 根修）：AC 含 [CHECK] 锚点的派发 prompt 必须带
// 判定对象契约段（re: 查评论 / file: 查文件），AC 无锚点 = prompt 字节
// 无契约段（不破 prompt cache）。单点实现 =
// nemesis_board::anchor::anchor_contract_block（本测试只钉注入面行为）。

#[cfg(feature = "cluster")]
#[test]
fn dispatch_prompt_injects_anchor_contract_block_only_when_anchored() {
    let dir = std::env::temp_dir().join(format!("nmb-web-bd-r2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store =
        std::sync::Arc::new(nemesis_board::BoardStore::open(&dir.join("b.db"), "NB").unwrap());

    // 无锚点：不注入契约段（字节与历史一致）。
    let plain = store
        .create_issue(nemesis_board::NewIssue {
            title: "无锚点单".into(),
            acceptance_criteria: Some("必须包含回归测试".into()),
            ..Default::default()
        })
        .unwrap();
    let p_plain = nemesis_workflow_core::dispatch::build_dispatch_prompt(
        &plain, None, None, None, None, None,
    );
    assert!(!p_plain.contains("验收锚点契约"), "{p_plain}");

    // re: + file: + exec: 全类：契约段三类说明齐全 + 自检行。
    let anchored = store
        .create_issue(nemesis_board::NewIssue {
            title: "锚点单".into(),
            acceptance_criteria: Some(
                "[CHECK] file:docs/api.md contains:鉴权\n\
                 [CHECK] re:交付完成\n\
                 [CHECK] exec:cargo test\n\
                 - 普通文字验收标准"
                    .into(),
            ),
            ..Default::default()
        })
        .unwrap();
    let p = nemesis_workflow_core::dispatch::build_dispatch_prompt(
        &anchored, None, None, None, None, None,
    );
    assert!(p.contains("[验收锚点契约（系统注入，交付前必读）]"), "{p}");
    assert!(p.contains("匹配的是你的**交付评论**文本"), "{p}");
    assert!(p.contains("匹配的是**交付文件**的存在/内容"), "{p}");
    assert!(p.contains("exec: 锚点在锚点根目录执行命令"), "{p}");
    assert!(p.contains("自检对象必须与锚点对象一致"), "{p}");
    assert!(p.contains("[契约结束]"), "{p}");
    // 契约段在验收标准段之后（判定对象说明紧贴判据）。
    let ac_pos = p.find("## 验收标准").unwrap();
    let contract_pos = p.find("[验收锚点契约").unwrap();
    assert!(contract_pos > ac_pos, "契约段应在验收标准段之后");
    let _ = std::fs::remove_dir_all(&dir);
}

/// PARENT_REVIEW_HOOK 的进程级共享录制器：OnceLock 先装先赢（agt_hook_setters /
/// reconcile 补联动 / SAN-06 联动测试都可能赢得装配权），闭包统一写这里——
/// 任何测试读同一真相，先后次序无关。终局收口 goal 批 3 起 cascade 对
/// 「非终态父单 + 全终态含 cancelled 子树」补发本钩子（真实钩子终局后父单
/// 转终态不再命中；录制器不落状态，可见面零变化），依赖「钩子未注册」
/// 缺省行为的联动测试必须先自装本录制器固定世界形态。
static AGT_PARENT_REVIEW_FIRED: std::sync::LazyLock<std::sync::Mutex<Vec<i64>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

/// 父单钩子共享录制闭包（[`AGT_PARENT_REVIEW_FIRED`] 的装配形态）。
fn parent_hook_recorder() -> std::sync::Arc<dyn Fn(i64) + Send + Sync> {
    std::sync::Arc::new(|pid| {
        AGT_PARENT_REVIEW_FIRED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pid);
    })
}

/// project_review 钩子的进程级共享录制器：OnceLock 先装先赢，两个测试
/// （agt_hook_setters 与 test_notify_project_review_guards_and_hook_fire）
/// 都可能赢得装配权——闭包统一写这里，双方读同一真相，先后次序无关。
#[cfg(feature = "cluster")]
static AGT_PROJECT_REVIEW_FIRED: std::sync::LazyLock<std::sync::Mutex<Vec<i64>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(Vec::new()));

#[cfg(feature = "cluster")]
#[test]
fn agt_hook_setters_first_ok_second_rejected_and_notify_missing_issue() {
    let dir = unique_dir("agt-hooks");
    let store = store_of(&make_ctx_with_board(&dir));
    // 三个 OnceLock 钩子：重复装配一律拒绝。parent hook 用共享录制器
    // （reconcile/SAN-06 联动测试也可能先赢得装配权，闭包行为统一），
    // project_review 与 notify 守卫用例共享录制器（赢家装配，双方读同一
    // Vec），避免 OnceLock 次序假失败。
    let _ = set_parent_review_hook(parent_hook_recorder());
    assert_eq!(
        set_parent_review_hook(std::sync::Arc::new(|_pid| {})).unwrap_err(),
        "parent review hook already set"
    );
    let _ = set_project_review_hook(std::sync::Arc::new(|pid| {
        AGT_PROJECT_REVIEW_FIRED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(pid);
    }));
    assert_eq!(
        set_project_review_hook(std::sync::Arc::new(|_pid| {})).unwrap_err(),
        "project review hook already set"
    );
    assert!(set_project_summary_hook(std::sync::Arc::new(|_pid| {})).is_ok());
    assert_eq!(
        set_project_summary_hook(std::sync::Arc::new(|_pid| {})).unwrap_err(),
        "project summary hook already set"
    );
    // 触发面对不存在 issue：get_issue Err → 诚实 no-op（946）
    notify_project_review_on_parent_done(&store, -99999);
    let _ = std::fs::remove_dir_all(&dir);
}

// 附录一：project_progress 环节矩阵（1030-1065 全臂 + 1070）---

#[cfg(feature = "cluster")]
#[test]
fn agt_project_progress_stage_matrix_and_priority() {
    let dir = unique_dir("agt-progress");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let proj = store
        .create_project(
            "环节矩阵",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let mk = |title: &str| nemesis_board::NewIssue {
        title: title.to_string(),
        project_id: Some(proj.id),
        ..Default::default()
    };
    let done = store.create_issue(mk("已完成单")).unwrap();
    let review = store.create_issue(mk("验收单")).unwrap();
    let blocked = store.create_issue(mk("受阻单")).unwrap();
    let parked = store.create_issue(mk("停车单")).unwrap();
    let _backlog = store.create_issue(mk("待派单")).unwrap();
    let redo = store.create_issue(mk("重做单")).unwrap();
    let dispatched = store.create_issue(mk("执行单")).unwrap();
    let cancelled = store.create_issue(mk("取消单")).unwrap();
    let actor = Actor::admin("agt");
    // backlog → 任意非终态：一步到位
    store
        .transition_issue(done.id, IssueStatus::Done, &actor)
        .unwrap();
    store
        .transition_issue(review.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(review.id, IssueStatus::InReview, &actor)
        .unwrap();
    store
        .transition_issue(blocked.id, IssueStatus::Blocked, &actor)
        .unwrap();
    store
        .transition_issue(redo.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(dispatched.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(cancelled.id, IssueStatus::Cancelled, &actor)
        .unwrap();
    // 停车单：todo + ⏸ 系统评论（与 sweep 同源标记）
    store
        .transition_issue(parked.id, IssueStatus::Todo, &actor)
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: parked.id,
            author: Actor::system("board"),
            content: format!("⏸ {PARK_NOTICE_MARK}（无可用节点）"),
            parent_id: None,
            ctype: CommentType::System,
        })
        .unwrap();
    // 执行单：在途派发（claim）→ 执行中（区别于重做单的「无在途 in_progress」）
    assert!(
        store
            .try_claim_dispatch("agt-task-exec", dispatched.id, "node-x", &actor)
            .unwrap()
            .is_some()
    );

    let full = super::project_progress(&store, proj.id).unwrap();
    let counts = &full["counts"];
    assert_eq!(counts["done"].as_i64(), Some(1));
    assert_eq!(counts["in_review"].as_i64(), Some(1));
    assert_eq!(counts["blocked"].as_i64(), Some(1));
    assert_eq!(counts["parked"].as_i64(), Some(1));
    assert_eq!(counts["backlog"].as_i64(), Some(1));
    assert_eq!(
        counts["in_progress"].as_i64(),
        Some(1),
        "无在途 in_progress=待重派"
    );
    assert_eq!(
        counts["dispatched"].as_i64(),
        Some(1),
        "有在途 in_progress=执行中"
    );
    assert_eq!(counts["cancelled"].as_i64(), Some(1));
    // 卡点优先级：受阻 > 其余
    assert_eq!(full["stage"].as_str(), Some("受阻"));
    // 逐单环节行完整
    assert_eq!(full["issues"].as_array().unwrap().len(), 8);

    // 各 stage 优先级单独验证：只建对应环节的单 → stage 命中对应臂
    let stage_of_only = |tag: &str, want: &str| {
        let p2 = store
            .create_project(
                &format!("只含{tag}"),
                "",
                None,
                "",
                "",
                None,
                None,
                nemesis_board::PROJECT_TYPE_PROJECT_DEV,
            )
            .unwrap();
        let i = store
            .create_issue(nemesis_board::NewIssue {
                title: tag.to_string(),
                project_id: Some(p2.id),
                ..Default::default()
            })
            .unwrap();
        match tag {
            "review" => {
                store
                    .transition_issue(i.id, IssueStatus::InProgress, &actor)
                    .unwrap();
                store
                    .transition_issue(i.id, IssueStatus::InReview, &actor)
                    .unwrap();
            }
            "parked" => {
                store
                    .transition_issue(i.id, IssueStatus::Todo, &actor)
                    .unwrap();
                store
                    .add_comment(nemesis_board::NewComment {
                        issue_id: i.id,
                        author: Actor::system("board"),
                        content: PARK_NOTICE_MARK.to_string(),
                        parent_id: None,
                        ctype: CommentType::System,
                    })
                    .unwrap();
            }
            "redo" => {
                store
                    .transition_issue(i.id, IssueStatus::InProgress, &actor)
                    .unwrap();
            }
            "dispatched" => {
                store
                    .transition_issue(i.id, IssueStatus::InProgress, &actor)
                    .unwrap();
                store
                    .try_claim_dispatch(&format!("agt-task-{}", p2.id), i.id, "node-x", &actor)
                    .unwrap();
            }
            "done" => {
                store
                    .transition_issue(i.id, IssueStatus::Done, &actor)
                    .unwrap();
            }
            _ => {}
        }
        let out = super::project_progress(&store, p2.id).unwrap();
        assert_eq!(out["stage"].as_str(), Some(want), "project {want}");
    };
    stage_of_only("review", "验收中");
    stage_of_only("parked", "停车待恢复");
    stage_of_only("dispatched", "执行中");
    stage_of_only("redo", "待重派");
    stage_of_only("plain", "待派发");
    stage_of_only("done", "已完成");
    // 空项目 → 未拆解；project_id 不存在 → get_project Err 臂（1070）也走通
    let empty = store
        .create_project(
            "空项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert_eq!(
        super::project_progress(&store, empty.id).unwrap()["stage"].as_str(),
        Some("未拆解")
    );
    assert_eq!(
        super::project_progress(&store, 424242).unwrap()["archive_integrity"],
        serde_json::json!(null),
        "get_project Err → (None, []) 诚实缺省"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 附录一：config.get / config.set 全键（4259-4479）---

#[tokio::test]
async fn agt_board_config_get_set_all_keys_and_rejections() {
    let dir = unique_dir("agt-config");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.json"), "{}").unwrap();
    let ctx = make_ctx_with_board(&dir);

    // config.get：读出 board 段（默认值）
    let got = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert!(got.is_object());

    // 全键 round-trip：布尔 / 整数 / 字符串 / null
    for (key, value) in [
        ("auto_review", serde_json::json!(true)),
        ("auto_accept", serde_json::json!(true)),
        ("auto_close_parent", serde_json::json!(true)),
        ("unlimited_mode", serde_json::json!(false)),
        ("conflict_auto_resolve", serde_json::json!(true)),
        ("dispatch_fallback", serde_json::json!(true)),
        // 三档化：字符串档位 round-trip（旧布尔上一行保真）。
        ("dispatch_fallback", serde_json::json!("off")),
        ("dispatch_fallback", serde_json::json!("role")),
        ("fingerprint_weighting", serde_json::json!(true)),
        ("worker_max_inflight", serde_json::json!(3)),
        // 职能工具供给裁剪开关 round-trip（默认 false=关）。
        ("worker.tool_trim.enabled", serde_json::json!(true)),
        ("worker.tool_trim.enabled", serde_json::json!(false)),
        ("dispatch_fallback_target", serde_json::json!("node-fix")),
        ("dispatch_fallback_target", serde_json::json!(null)),
        ("review.selfcheck", serde_json::json!(true)),
        ("review.auto_close_project", serde_json::json!(true)),
        ("plan.auto_confirm", serde_json::json!(true)),
        // 超宿主环境验收标准开关 round-trip（默认 false=拦）。
        ("plan.allow_out_of_env_criteria", serde_json::json!(true)),
        ("plan.allow_out_of_env_criteria", serde_json::json!(false)),
        ("plan.model", serde_json::json!("big-model")),
        ("plan.model", serde_json::json!(null)),
        ("max_redispatch", serde_json::json!(7)),
        ("review.max_turns", serde_json::json!(4)),
        ("review.max_unsure_streak", serde_json::json!(11)),
        ("review.max_unsure_streak", serde_json::json!(0)),
        ("review.checkers", serde_json::json!(3)),
        ("budget.max_subissues_per_parent", serde_json::json!(9)),
        ("budget.max_total_redispatch", serde_json::json!(11)),
        ("budget.wall_clock_budget_secs", serde_json::json!(3600)),
        ("budget.max_tokens_per_parent", serde_json::json!(123456)),
        ("budget.max_send_retries", serde_json::json!(4)),
        ("dispatch_timeout_secs", serde_json::json!(1800)),
        ("discussion.retention_days", serde_json::json!(30)),
        (
            "discussion.max_agent_turns_per_thread",
            serde_json::json!(6),
        ),
        ("discussion.hourly_budget_per_node", serde_json::json!(20)),
        ("discussion.rate_limit_per_min", serde_json::json!(10)),
    ] {
        let out = dispatch(
            &ctx,
            "config.set",
            serde_json::json!({ "key": key, "value": value }),
        )
        .await
        .unwrap_or_else(|e| panic!("config.set {key} 失败: {e}"))
        .unwrap();
        assert_eq!(out["updated"], serde_json::json!(true), "{key}");
    }

    // 拒绝臂：类型错 / 范围错 / 未知键 / 缺 home
    for (key, value, why) in [
        ("worker_max_inflight", serde_json::json!(-1), "非负整数"),
        ("worker_max_inflight", serde_json::json!("x"), "非负整数"),
        (
            "worker.tool_trim.enabled",
            serde_json::json!("yes"),
            "需要布尔值",
        ),
        (
            "dispatch_fallback_target",
            serde_json::json!(3),
            "字符串或 null",
        ),
        ("plan.model", serde_json::json!(true), "字符串或 null"),
        (
            "dispatch_fallback",
            serde_json::json!("wrong"),
            "\"off\"|\"role\"|\"full\"",
        ),
        ("max_redispatch", serde_json::json!(-2), "非负整数"),
        ("review.max_turns", serde_json::json!(1.5), "非负整数"),
        (
            "review.max_unsure_streak",
            serde_json::json!(-1),
            "非负整数",
        ),
        ("review.checkers", serde_json::json!(9), "1..=5"),
        ("budget.max_send_retries", serde_json::json!(-3), "非负整数"),
        (
            "budget.max_send_retries",
            serde_json::json!("many"),
            "非负整数",
        ),
        (
            "budget.wall_clock_budget_secs",
            serde_json::json!(null),
            "非负整数",
        ),
        (
            "dispatch_timeout_secs",
            serde_json::json!("soon"),
            "非负整数",
        ),
        ("discussion.retention_days", serde_json::json!(null), "整数"),
    ] {
        let err = dispatch(
            &ctx,
            "config.set",
            serde_json::json!({ "key": key, "value": value }),
        )
        .await
        .unwrap_err();
        assert!(err.contains(why), "{key} = {value}: {err}");
    }
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "not.a.key", "value": true }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("未知或不允许"), "{err}");

    // config.get 无 home → 报错（4260）
    let mut ctx_nohome = make_ctx_with_board(&dir);
    ctx_nohome.home = None;
    assert!(
        dispatch(&ctx_nohome, "config.get", serde_json::json!({}))
            .await
            .is_err()
    );
    // config.set 缺 value（4272）
    assert!(
        dispatch(
            &ctx,
            "config.set",
            serde_json::json!({ "key": "auto_review" })
        )
        .await
        .is_err()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 附录一：audit 族（4208-4256）---

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_audit_list_offset_action_rollback_and_retry_merge() {
    let dir = unique_dir("agt-audit");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("agt");
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "审计单".into(),
            ..Default::default()
        })
        .unwrap();
    // done 落定 → 造一条 auto_decide 决策 → rollback 有靶子
    store
        .transition_issue(issue.id, IssueStatus::Done, &actor)
        .unwrap();
    store
        .add_activity(
            issue.id,
            &actor,
            "auto_decide",
            Some("{\"verdict\":\"done\"}"),
        )
        .unwrap();
    let decisions = store
        .list_recent_activity_paged(50, 0, Some("auto_decide"))
        .unwrap();
    assert_eq!(decisions.len(), 1, "前置：恰一条 auto_decide");

    // audit.list：action 过滤 + offset 翻页（4217-4221）
    let out = dispatch(
        &ctx,
        "audit.list",
        serde_json::json!({ "limit": 5, "offset": 0, "action": "auto_decide" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["decisions"].as_array().unwrap().len(), 1);
    let out2 = dispatch(
        &ctx,
        "audit.list",
        serde_json::json!({ "offset": 1, "action": "auto_decide" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        out2["decisions"].as_array().unwrap().len(),
        0,
        "offset 跳过"
    );

    // audit.rollback：activity_id 定位 auto_decide + done 单 → 回 in_review（4224-4237）
    let act_id = decisions[0].activity.id;
    let out3 = dispatch(
        &ctx,
        "audit.rollback",
        serde_json::json!({ "activity_id": act_id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out3["rolled_back"], serde_json::json!(true));
    assert_eq!(
        store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview
    );
    // 缺 activity_id（4229）
    assert!(
        dispatch(&ctx, "audit.rollback", serde_json::json!({}))
            .await
            .is_err()
    );

    // audit.retry_merge：钩子未安装 → 诚实报错（4247-4249）
    let err = dispatch(
        &ctx,
        "audit.retry_merge",
        serde_json::json!({ "id": issue.id }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("钩子未安装"), "{err}");
    // 安装钩子（OnceLock 进程级；本批次唯一安装点）→ 结果透传（4250-4256）
    set_retry_merge_hook(std::sync::Arc::new(|i| {
        Ok(serde_json::json!({ "retried": i.id, "tasks": [] }))
    }));
    let out4 = dispatch(
        &ctx,
        "audit.retry_merge",
        serde_json::json!({ "id": issue.id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out4["retried"], serde_json::json!(issue.id));
    let _ = std::fs::remove_dir_all(&dir);
}

// 附录一：评审重触发（review.retrigger，机制加固）---

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_review_retrigger_gate_hook_and_trace() {
    let dir = unique_dir("agt-retrig");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("agt");
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "重触发单".into(),
            ..Default::default()
        })
        .unwrap();
    // backlog → in_progress → in_review（合法阶梯）。
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InReview, &actor)
        .unwrap();

    // ① 非 in_review 诚实拒绝（钩子装不装都不该走到）。
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &actor)
        .unwrap();
    let err = dispatch(
        &ctx,
        "review.retrigger",
        serde_json::json!({ "id": issue.id }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("in_review"), "{err}");
    store
        .transition_issue(issue.id, IssueStatus::InReview, &actor)
        .unwrap();

    // ② 缺 number/id → 参数错误。
    assert!(
        dispatch(&ctx, "review.retrigger", serde_json::json!({}))
            .await
            .is_err()
    );

    // ③ 钩子未安装 → 诚实报错（本测试是 REVIEW_RETRIGGER_HOOK 唯一安装
    //    点，安装前 get() 恒 None；number 寻址顺带覆盖）。
    let err = dispatch(
        &ctx,
        "review.retrigger",
        serde_json::json!({ "number": issue.number }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("钩子未安装"), "{err}");

    // ④ 安装钩子 → number 寻址命中、按 issue.id 触发、留痕评论、响应形态。
    let fired = std::sync::Arc::new(std::sync::Mutex::new(Vec::<i64>::new()));
    let fired2 = fired.clone();
    let _ = set_review_retrigger_hook(std::sync::Arc::new(move |issue_id: i64| {
        fired2.lock().unwrap().push(issue_id);
    }));
    let out = dispatch(
        &ctx,
        "review.retrigger",
        serde_json::json!({ "number": issue.number }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["retriggered"], serde_json::json!(true));
    assert_eq!(out["issue"], serde_json::json!(issue.number));
    assert_eq!(
        fired.lock().unwrap().as_slice(),
        &[issue.id],
        "钩子按 issue.id 触发"
    );
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("人工触发重新验收评审")),
        "必须留系统评论：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );

    // ⑤ number 不存在 → 诚实报错（不 panic 不静默）。
    let err = dispatch(
        &ctx,
        "review.retrigger",
        serde_json::json!({ "number": "NB-99999" }),
    )
    .await
    .unwrap_err();
    assert!(!err.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

// 项目收口复评臂（project_escalate_human 死路根修）---

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_project_retrigger_arm_gates_hook_and_trace() {
    let dir = unique_dir("agt-proj-retrig");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("agt");
    let pid = store
        .create_project(
            "复评项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "项目父单".into(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(parent.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(parent.id, IssueStatus::InReview, &actor)
        .unwrap();
    store
        .transition_issue(parent.id, IssueStatus::Done, &actor)
        .unwrap();

    // ① 项目不存在 → 诚实报错。
    let err = dispatch(
        &ctx,
        "review.retrigger",
        serde_json::json!({ "project_id": 987654 }),
    )
    .await
    .unwrap_err();
    assert!(!err.is_empty(), "{err}");

    // ② 钩子未安装 → 诚实报错（PROJECT_REVIEW_RETRIGGER_HOOK 唯一安装点
    //    在本测试；装之前的 get() 恒 None）。
    let err = dispatch(
        &ctx,
        "review.retrigger",
        serde_json::json!({ "project_id": pid }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("钩子未安装"), "{err}");

    // ③ 安装钩子 → project_id 寻址命中、按 project_id 触发、父单留痕。
    let fired = std::sync::Arc::new(std::sync::Mutex::new(Vec::<i64>::new()));
    let fired2 = fired.clone();
    let _ = set_project_review_retrigger_hook(std::sync::Arc::new(move |project_id: i64| {
        fired2.lock().unwrap().push(project_id);
    }));
    let out = dispatch(
        &ctx,
        "review.retrigger",
        serde_json::json!({ "project_id": pid }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["retriggered"], serde_json::json!(true));
    assert_eq!(out["project_id"], serde_json::json!(pid));
    assert_eq!(
        fired.lock().unwrap().as_slice(),
        &[pid],
        "钩子按 project_id 触发"
    );
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("人工触发项目收口复评")),
        "父单必须留系统注记：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );

    // ④ 非终态顶层父单 → 诚实拒绝（先收口父单再复评项目）。
    let pid2 = store
        .create_project(
            "复评项目2",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let _parent2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "未完成父单".into(),
            project_id: Some(pid2),
            ..Default::default()
        })
        .unwrap();
    let err = dispatch(
        &ctx,
        "review.retrigger",
        serde_json::json!({ "project_id": pid2 }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("未终态"), "{err}");
    // BUG 2026-12-01 生产审计：cancelled 是终态不拒复评（settled 语义）——
    // 范围缺口裁决在评审侧范围缺口臂，复评放行直达。
    let parent2 = store
        .list_issues(&nemesis_board::models::IssueFilter {
            project_id: Some(pid2),
            ..Default::default()
        })
        .unwrap()
        .pop()
        .unwrap();
    store
        .transition_issue(
            parent2.id,
            nemesis_board::models::IssueStatus::Cancelled,
            &nemesis_board::Actor::agent("n"),
        )
        .unwrap();
    let out = dispatch(
        &ctx,
        "review.retrigger",
        serde_json::json!({ "project_id": pid2 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["retriggered"], serde_json::json!(true));
    let _ = std::fs::remove_dir_all(&dir);
}

// 附录一：autopilot cron 装配 / 同步 / 摘除（3279-3390）---

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_autopilot_cron_arm_patch_follow_sync_and_disarm() {
    let dir = unique_dir("agt-apcron");
    let cron = std::sync::Arc::new(std::sync::Mutex::new(nemesis_cron::CronService::new(
        &dir.join("cron.db").to_string_lossy(),
    )));
    let svc_store = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(Arc::new(svc_store), NodeRole::Coordinator),
        None,
        None,
        Some(cron.clone()),
    );
    let store = store_of(&ctx);

    // autopilot.create：cron 注入 → 即时登记并回填 job id（arm_autopilot_job 3270-3274）
    let created = dispatch(
        &ctx,
        "autopilot.create",
        serde_json::json!({
            "name": "同步规则", "title": "定时活", "cron": "*/5 * * * *",
            "enabled": true, "description": "d"
        }),
    )
    .await;
    let created = match created {
        Ok(v) => v.unwrap(),
        Err(e) => panic!("autopilot.create 失败: {e}"),
    };
    let ap_id = created["autopilot"]["id"].as_i64().unwrap();
    let job_id = created["autopilot"]["cron_job_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!job_id.is_empty(), "已登记 job id");

    // autopilot.update：cron 变更 → patch 跟随既有 job（patch 臂 3294-3305）
    let updated = dispatch(
        &ctx,
        "autopilot.update",
        serde_json::json!({ "id": ap_id, "cron": "*/7 * * * *", "enabled": false }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        updated["autopilot"]["cron_job_id"].as_str(),
        Some(job_id.as_str()),
        "跟随 patch 不换 job"
    );

    // sync_autopilot_jobs：孤儿清理 + 缺失补登记 + 既有跟随（3349-3390）
    {
        let svc = cron.lock().unwrap();
        let sched = nemesis_cron::CronSchedule {
            kind: "cron".into(),
            at_ms: None,
            every_ms: None,
            expr: Some("*/9 * * * *".into()),
            tz: None,
        };
        // 后 `board-ap:{i64}` 是保留命名空间：内部旁路
        // （add_job_internal）是这类名字的唯一来源，这里用它造幽灵作业。
        // 孤儿判据按全形态——整数 id 且未注册才在射程内。
        svc.add_job_internal(
            "board-ap:999999",
            sched,
            "",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    }
    // 造缺失：另一条规则不登记（cron_job_id 留空）
    let missing = store
        .create_autopilot(&nemesis_board::NewAutopilot {
            mode: nemesis_board::models::AUTOPILOT_MODE_LIVE.to_string(),
            name: "缺登记".into(),
            title: "t".into(),
            cron: "*/11 * * * *".into(),
            description: String::new(),
            priority: nemesis_board::models::priority::MEDIUM,
            project_id: None,
            target: String::new(),
            enabled: true,
            auto_plan: false,
            acceptance_criteria: None,
            session_key: None,
        })
        .unwrap();
    // job 名约定 = board-ap:{autopilot_id}（不是规则名）
    let missing_job_name = format!("board-ap:{}", missing.id);
    let rearmed = super::sync_autopilot_jobs(&cron, &store).unwrap();
    assert!(rearmed >= 1, "至少补登记缺失规则: {rearmed}");
    {
        let svc = cron.lock().unwrap();
        let names: Vec<String> = svc.list_jobs(true).iter().map(|j| j.name.clone()).collect();
        assert!(
            !names.iter().any(|n| n == "board-ap:999999"),
            "孤儿 job 已清理: {names:?}"
        );
        assert!(names.contains(&missing_job_name), "{names:?}");
    }
    // 存量死排程规则（绕过入口直落库的形态）→ sync
    // 只跳过该条（per-rule 隔离），其余规则照常挂载，整体不 Err。
    let dead = store
        .create_autopilot(&nemesis_board::NewAutopilot {
            mode: nemesis_board::models::AUTOPILOT_MODE_LIVE.to_string(),
            name: "存量死规则".into(),
            title: "t".into(),
            cron: "0 0 30 2 *".into(),
            description: String::new(),
            priority: nemesis_board::models::priority::MEDIUM,
            project_id: None,
            target: String::new(),
            enabled: true,
            auto_plan: false,
            acceptance_criteria: None,
            session_key: None,
        })
        .unwrap();
    super::sync_autopilot_jobs(&cron, &store).unwrap();
    {
        let svc = cron.lock().unwrap();
        let names: Vec<String> = svc.list_jobs(true).iter().map(|j| j.name.clone()).collect();
        assert!(
            !names.contains(&format!("board-ap:{}", dead.id)),
            "死排程规则不得挂载: {names:?}"
        );
        assert!(
            names.contains(&missing_job_name),
            "坏规则不得阻塞其余规则挂载: {names:?}"
        );
    }
    assert!(
        store.get_autopilot(dead.id).unwrap().cron_job_id.is_none(),
        "被跳过的规则不得回填 job id"
    );
    // disarm：job 不存在 → warn 不炸（3328-3330）
    let ap = store.get_autopilot(ap_id).unwrap();
    let mut ghost = ap.clone();
    ghost.cron_job_id = Some("board-ap:no-such-job".to_string());
    super::disarm_autopilot_job(&ctx, &ghost);
    // cron 未注入的 ctx → arm no-op Ok（3270-3272）
    let bare = make_ctx_with_board(&dir);
    let _ = dispatch(
        &bare,
        "autopilot.create",
        serde_json::json!({
            "name": "无cron规则", "title": "t", "cron": "*/13 * * * *"
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_autopilot_validate_and_issues_listing() {
    let dir = unique_dir("agt-aplist");
    let ctx = make_ctx_with_board(&dir);
    // 非法 cron 表达式 → create 拒绝（validate_schedule 臂）
    let r = dispatch(
        &ctx,
        "autopilot.create",
        serde_json::json!({ "name": "坏规则", "title": "t", "cron": "不是cron" }),
    )
    .await;
    assert!(r.is_err(), "非法 cron 必须被拒");
    // 解析通过但永不匹配（2 月没有 30 日）→ create 拒绝
    // 且 store 不落规则（先验后写，不留「已创建」的静默僵尸）。
    let r = dispatch(
        &ctx,
        "autopilot.create",
        serde_json::json!({ "name": "死规则", "title": "t", "cron": "0 0 30 2 *" }),
    )
    .await;
    assert!(r.is_err(), "语义死排程必须被拒");
    let store = store_of(&ctx);
    assert!(
        store.list_autopilots().unwrap().is_empty(),
        "拒绝后不得留规则: {:?}",
        store.list_autopilots().unwrap()
    );
    // 同表达式 enabled=false → 放行（停用规则不排程）。
    let out = dispatch(
        &ctx,
        "autopilot.create",
        serde_json::json!({
            "name": "停用死规则", "title": "t", "cron": "0 0 30 2 *", "enabled": false
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["autopilot"]["enabled"], serde_json::json!(false));
    // update 把启用规则 cron 改成死表达式 → 拒绝且 store 值不变（先验后写）。
    let good = store
        .create_autopilot(&nemesis_board::NewAutopilot {
            mode: nemesis_board::models::AUTOPILOT_MODE_LIVE.to_string(),
            name: "好规则".into(),
            title: "t".into(),
            cron: "*/5 * * * *".into(),
            description: String::new(),
            priority: nemesis_board::models::priority::MEDIUM,
            project_id: None,
            target: String::new(),
            enabled: true,
            auto_plan: false,
            acceptance_criteria: None,
            session_key: None,
        })
        .unwrap();
    let r = dispatch(
        &ctx,
        "autopilot.update",
        serde_json::json!({ "id": good.id, "cron": "* * 31 4 *" }),
    )
    .await;
    assert!(r.is_err(), "update 改死排程必须被拒");
    assert_eq!(
        store.get_autopilot(good.id).unwrap().cron,
        "*/5 * * * *",
        "拒绝后 store cron 不得被改"
    );
    // 存量死规则 enable → 拒绝（复活僵尸入口封死）。
    let dead_id = out["autopilot"]["id"].as_i64().unwrap();
    let r = dispatch(
        &ctx,
        "autopilot.update",
        serde_json::json!({ "id": dead_id, "enabled": true }),
    )
    .await;
    assert!(r.is_err(), "enable 死规则必须被拒");
    assert!(
        !store.get_autopilot(dead_id).unwrap().enabled,
        "拒绝后 store enabled 不得翻转"
    );
    // autopilot.issues：按 origin 列单（3765-3771）
    let out = dispatch(
        &ctx,
        "autopilot.runs",
        serde_json::json!({ "id": 1, "limit": 5 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issues"], serde_json::json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// AGT 覆盖率批次附录二：派发闸 / project.resume / sweep /
// 重平衡 / 级联阻塞 / planner / plan 链（全部 cluster-gated）。
// ===========================================================================

#[cfg(feature = "cluster")]
use nemesis_agent::r#loop::{AgentLoop, LlmMessage, LlmProvider, LlmResponse};
#[cfg(feature = "cluster")]
use nemesis_agent::types::AgentConfig;

/// 恒输出非 JSON 文本的 provider（planner 解析三轮全败 / 链失败臂）。
#[cfg(feature = "cluster")]
struct AgtBadPlannerProvider;
/// 恒输出合法 plan JSON 的 provider。
#[cfg(feature = "cluster")]
struct AgtGoodPlannerProvider;
#[cfg(feature = "cluster")]
const AGT_PLAN_JSON: &str = r#"[{"title":"子任务甲","acceptance_criteria":"存在回归测试"},{"title":"子任务乙","depends_on":[0]}]"#;

#[cfg(feature = "cluster")]
#[async_trait::async_trait]
impl LlmProvider for AgtBadPlannerProvider {
    async fn chat(
        &self,
        _: &str,
        _: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "我建议拆成两步：先写代码再补测试。".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

#[cfg(feature = "cluster")]
#[async_trait::async_trait]
impl LlmProvider for AgtGoodPlannerProvider {
    async fn chat(
        &self,
        _: &str,
        _: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: AGT_PLAN_JSON.to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 按提示词分流的 provider：起草形态（user prompt 含「起草」）回可配置
/// 的 AC 文本；planner 形态回合法计划 JSON。`draft_reply: None` = 起草
/// 形态也回 JSON 数组（护栏拒绝臂——模型误入拆解角色）。
#[cfg(feature = "cluster")]
struct AgtAcDraftProvider {
    draft_reply: Option<&'static str>,
}

#[cfg(feature = "cluster")]
#[async_trait::async_trait]
impl LlmProvider for AgtAcDraftProvider {
    async fn chat(
        &self,
        _: &str,
        messages: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let drafting = messages
            .iter()
            .rfind(|m| m.role == "user")
            .map(|m| m.content.contains("起草"))
            .unwrap_or(false);
        let content = if drafting {
            self.draft_reply
                .unwrap_or(r#"[{"title":"误入拆解形态"}]"#)
                .to_string()
        } else {
            AGT_PLAN_JSON.to_string()
        };
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}
#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_issue_draft_ac_returns_draft_without_persisting() {
    let dir = unique_dir("agt-draft-ac-ws");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    // ④-d：起草走 S2 接缝——装 recording double 断言接缝调用契约（真实
    // 链效果语义归 bot 侧 board_plan_effect 测试）；agent loop 构造保留
    // （web 臂仍要求 agent 在场才可达接缝）。
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtAcDraftProvider {
            draft_reply: Some("- 草稿条目一\n- 草稿条目二"),
        }),
        AgentConfig::default(),
    ));
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        None,
        Some(al),
        None,
    );
    let prompts: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    effect_seams::install_ac_draft_run(Arc::new({
        let prompts = prompts.clone();
        move |_al, user_prompt| {
            prompts.lock().unwrap().push(user_prompt.clone());
            Box::pin(async move { Ok("- 草稿条目一\n- 草稿条目二".to_string()) })
        }
    }));
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "待起草父单".into(),
            ..Default::default()
        })
        .unwrap();
    let child = store
        .create_issue(nemesis_board::NewIssue {
            title: "已交付子单".into(),
            parent_issue_id: Some(parent.id),
            acceptance_criteria: Some("子基线".into()),
            ..Default::default()
        })
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: child.id,
            author: Actor::agent("w"),
            content: "交付完成".to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    // 草稿不落库（保存决定权在用户）。契约更新：store 建单已
    // 自动生成 AC——「不落库」的正确断言 = 起草前后 AC 逐字节不变。
    let ac_before = store.get_issue(parent.id).unwrap().acceptance_criteria;
    assert!(ac_before.is_some(), "建单自动生成 AC 已在场（新契约基线）");
    let out = dispatch(
        &ctx,
        "issue.draft_ac",
        serde_json::json!({ "id": parent.id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issue"], serde_json::json!(parent.number), "{out}");
    assert_eq!(
        out["draft"],
        serde_json::json!("- 草稿条目一\n- 草稿条目二")
    );
    // 接缝调用契约：恰一次、prompt 携带父单材料与子单交付评论。
    {
        let got = prompts.lock().unwrap();
        assert_eq!(got.len(), 1, "S2 接缝应恰好调用一次: {got:?}");
        assert!(
            got[0].contains("待起草父单"),
            "prompt 应含父单材料: {}",
            got[0]
        );
        assert!(
            got[0].contains("交付完成"),
            "prompt 应含子单交付评论: {}",
            got[0]
        );
    }
    assert_eq!(
        store.get_issue(parent.id).unwrap().acceptance_criteria,
        ac_before,
        "起草只回前端预填，不改 store"
    );

    // agent 未运行 → 诚实报错（不是 panic / 静默空）。
    let dir2 = unique_dir("agt-draft-ac-noagent");
    let ctx2 = make_ctx_with_board(&dir2);
    let err = dispatch(&ctx2, "issue.draft_ac", serde_json::json!({ "id": 1 }))
        .await
        .unwrap_err();
    assert!(err.contains("agent 未运行"), "{err}");

    // commands() 注册（契约：system.commands 汇总发布）。
    let cmds = super::BoardHandler.commands();
    assert!(
        cmds.contains(&"issue.draft_ac"),
        "issue.draft_ac 未注册: {cmds:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_issue_plan_stage_one_spawns_seam_contract() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）；
    // S1 接缝槽是进程级全局，装 double 的测试同锁串行防互踩。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-plan1");
    let store = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    // agent loop 构造保留（web 臂要求 agent 在场），真实链效果语义归 bot 侧。
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(Arc::new(store), NodeRole::Coordinator),
        None,
        Some(al),
        None,
    );
    let calls: Arc<std::sync::Mutex<Vec<(i64, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    effect_seams::install_plan_chain_spawn(Arc::new({
        let calls = calls.clone();
        move |req| {
            calls
                .lock()
                .unwrap()
                .push((req.issue.id, req.plan_id.clone()));
            Ok(())
        }
    }));
    let issue = store_of(&ctx)
        .create_issue(nemesis_board::NewIssue {
            title: "一段拆解单".into(),
            ..Default::default()
        })
        .unwrap();
    let out = dispatch(&ctx, "issue.plan", serde_json::json!({ "id": issue.id }))
        .await
        .unwrap()
        .unwrap();
    // 一段契约：响应 planning + plan- 前缀新 id；S1 接缝恰一次且参数对号。
    assert_eq!(out["status"], serde_json::json!("planning"));
    let plan_id = out["plan_id"].as_str().unwrap().to_string();
    assert!(plan_id.starts_with("plan-"), "{out}");
    let got = calls.lock().unwrap();
    assert_eq!(got.len(), 1, "S1 接缝应恰好调用一次: {got:?}");
    assert_eq!(got[0], (issue.id, plan_id), "接缝参数应对号: {got:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_dispatch_gates_matrix() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-dispatch");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(
        nemesis_cluster::types::ClusterConfig::default(),
    ));
    // 注入可解析到哑对端的 client（rpc client 前置检查先于各
    // 状态闸后的派发管线——裸 Cluster::new 会零副作用早拒，走不到注册表
    // 归一化/拓扑闸/完整派发管线；哑 listener 让 send 挂在外层超时，同步
    // 断言窗口内 claim 行保持在途）。
    inject_silent_peer_client(&cluster, &[("node-b", silent_peer_addr())]);
    cluster.register_node(nemesis_cluster::types::ExtendedNodeInfo {
        base: nemesis_cluster::types::NodeInfo {
            id: "node-b".into(),
            name: "Node-B".into(),
            role: nemesis_cluster::types::NodeRole::Worker,
            address: silent_peer_addr(),
            category: "development".into(),
            last_seen: chrono::Local::now().to_rfc3339(),
        },
        status: nemesis_cluster::types::NodeStatus::Online,
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    // 拓扑硬闸臂的 far-node-9 同理须是已知节点（归一化拒绝先于拓扑闸）。
    cluster.register_node(nemesis_cluster::types::ExtendedNodeInfo {
        base: nemesis_cluster::types::NodeInfo {
            id: "far-node-9".into(),
            name: "Far-Node-9".into(),
            role: nemesis_cluster::types::NodeRole::Worker,
            address: "10.0.0.9:9000".into(),
            category: "development".into(),
            last_seen: chrono::Local::now().to_rfc3339(),
        },
        status: nemesis_cluster::types::NodeStatus::Online,
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        Some(cluster),
        None,
        None,
    );
    let actor = Actor::admin("agt");

    // 状态闸：终态不可派发（双档拍板：各臂钉集群档——默认本地档 +
    // 非本地词显式指派/目标在档位预检就被 loud 拒，盖住本矩阵要逐闸
    // 验证的状态/重复/冻结/拓扑语义）
    let done_issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "已完成".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(done_issue.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    store
        .transition_issue(done_issue.id, IssueStatus::Done, &actor)
        .unwrap();
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": done_issue.id, "target": "node-b" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("不可派发"), "{err}");

    // 重复派发闸：已有在途派发
    let busy = store
        .create_issue(nemesis_board::NewIssue {
            title: "在途单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(busy.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    store
        .try_claim_dispatch("agt-task-busy", busy.id, "node-b", &actor)
        .unwrap();
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": busy.id, "target": "node-b" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("已有进行中的派发"), "{err}");

    // 显式 target 空白 → 拒
    let blank = store
        .create_issue(nemesis_board::NewIssue {
            title: "空白目标".into(),
            ..Default::default()
        })
        .unwrap();
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": blank.id, "target": "   " }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("target 不能为空"), "{err}");

    // manager_self 指派 → 本机执行不支持远端
    let mine = store
        .create_issue(nemesis_board::NewIssue {
            title: "本机单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .assign_issue(
            mine.id,
            Some(AssignmentType::ManagerSelf),
            Some("me".into()),
            &actor,
        )
        .unwrap();
    let err = dispatch(&ctx, "issue.dispatch", serde_json::json!({ "id": mine.id }))
        .await
        .unwrap_err();
    assert!(err.contains("manager_self"), "{err}");

    // 无指派无 target → 缺少派发目标
    let orphan = store
        .create_issue(nemesis_board::NewIssue {
            title: "无目标单".into(),
            ..Default::default()
        })
        .unwrap();
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": orphan.id }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("缺少派发目标"), "{err}");

    // worker 指派 → target 解析自 assignee_id → 走完整派发管线到同步成功
    //（submit → backlog → in_progress 派发转移 → 回填 → claim；连接失败在
    // spawn 内异步终结，不进同步断言窗口）。
    let resolved = store
        .create_issue(nemesis_board::NewIssue {
            title: "指派解析单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(resolved.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    store
        .assign_issue(
            resolved.id,
            Some(AssignmentType::Worker),
            Some("node-b".into()),
            &actor,
        )
        .unwrap();
    dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": resolved.id }),
    )
    .await
    .unwrap();
    assert_eq!(
        store.get_issue(resolved.id).unwrap().status,
        IssueStatus::InProgress,
        "backlog → in_progress 派发转移放行臂"
    );

    // 已在途单再派 → 重复闸先行（状态闸已放行 in_progress）
    let err2 = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": resolved.id }),
    )
    .await
    .unwrap_err();
    assert!(err2.contains("已有进行中的派发"), "{err2}");

    // 冲突冻结闸（双档拍板：项目钉集群档，同矩阵口径）
    let proj = store
        .create_project(
            "冻结项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    store
        .set_project_execution(proj.id, ExecutionTier::Cluster)
        .unwrap();
    let frozen = store
        .create_issue(nemesis_board::NewIssue {
            title: "冻结单".into(),
            project_id: Some(proj.id),
            ..Default::default()
        })
        .unwrap();
    store.set_project_conflict_frozen(proj.id, true).unwrap();
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": frozen.id, "target": "node-b" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("冲突冻结"), "{err}");
    store.set_project_conflict_frozen(proj.id, false).unwrap();

    // 拓扑硬闸：远端 target + file: 锚点 = 拒
    let anchored = store
        .create_issue(nemesis_board::NewIssue {
            title: "锚点单".into(),
            acceptance_criteria: Some("[CHECK] file:src/main.rs exists".into()),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(anchored.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": anchored.id, "target": "far-node-9" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("拒绝派发") && err.contains("file:"), "{err}");

    // project_id 指向已删除项目（存量幽灵行——引用完整性闸后
    // create 不再接受，直连 SQLite 删行复刻存量形态）：两个诚实降级点，
    // 命中哪个取决于 BASELINE_PUSHER OnceLock 的装配赢家（基线测试同进程
    // 并行）——基线装配先跑 = push_dispatch_baseline 的 get_project Err
    // 弃派（「派发中止」）；未装配先跑 = 联动 link_project_on_dispatch 只
    // warn，派发照走（注入 client 后同步成功）。两臂都是诚实路径。
    let ghost_project = store
        .create_project(
            "矩阵幽灵项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    // 双档拍板：项目钉集群档（删行前置——幽灵行语义不受档位影响，但
    // 删行后 set 不可达）。
    store
        .set_project_execution(ghost_project.id, ExecutionTier::Cluster)
        .unwrap();
    let ghost_proj = store
        .create_issue(nemesis_board::NewIssue {
            title: "幽灵项目单".into(),
            project_id: Some(ghost_project.id),
            ..Default::default()
        })
        .unwrap();
    {
        let conn = rusqlite::Connection::open(dir.join("board.db")).unwrap();
        conn.execute("DELETE FROM project WHERE id = ?1", [ghost_project.id])
            .unwrap();
    }
    // 基线 pusher 未装配：联动只 warn，派发照走完整同步管线。
    if let Err(e) = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": ghost_proj.id, "target": "node-b" }),
    )
    .await
    {
        assert!(e.contains("派发中止") || e.contains("not found"), "{e}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_project_resume_frozen_replay_refreeze_and_candidate_filter() {
    let dir = unique_dir("agt-resume");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let cluster = offline_cluster(&dir, "node-a");
    let actor = Actor::admin("agt");
    let proj = store
        .create_project(
            "恢复项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let mk = |title: &str| nemesis_board::NewIssue {
        title: title.to_string(),
        project_id: Some(proj.id),
        ..Default::default()
    };
    // 候选过滤臂：in_review 跳过 / 有子单的父单跳过 / 在途跳过；候选 =
    // 两个干净叶子（父单本身因有子单被跳过，其子叶子是合法派发单元）。
    let review = store.create_issue(mk("验收中")).unwrap();
    store
        .transition_issue(review.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(review.id, IssueStatus::InReview, &actor)
        .unwrap();
    let parent = store.create_issue(mk("父单")).unwrap();
    let child = store
        .create_issue(nemesis_board::NewIssue {
            title: "叶子".into(),
            project_id: Some(proj.id),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let busy = store.create_issue(mk("在途")).unwrap();
    store
        .try_claim_dispatch("agt-task-busy2", busy.id, "node-b", &actor)
        .unwrap();
    let leaf = store.create_issue(mk("干净叶子")).unwrap();

    // 回放钩子（OnceLock 进程级唯一安装点）：switch=false → 保留冻结；
    // switch=true → 解冻并落回放（覆盖 resume 冻结三分支）。
    let unfreeze = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook_store = store.clone();
    let hook_flag = unfreeze.clone();
    super::set_resume_replay_hook(Arc::new(move |pid| {
        if hook_flag.load(std::sync::atomic::Ordering::SeqCst) {
            hook_store.set_project_conflict_frozen(pid, false).unwrap();
        }
        Ok(serde_json::json!({ "unfrozen": true, "manual_commit": 1 }))
    }));

    // ① 未冻结 + dry_run → 候选预览（三类非候选全过滤；无目标行附
    //    match_detail 差什么明细）
    let out = super::project_resume(
        &store,
        &super::dispatch::matcher_candidates(&store, &cluster),
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        None,
        proj.id,
        true,
        &actor,
    )
    .await
    .unwrap();
    assert_eq!(out["dry_run"], serde_json::json!(true), "{out}");
    let cands = out["candidates"].as_array().unwrap();
    assert_eq!(cands.len(), 2, "{out:?}");
    let ids: Vec<i64> = cands
        .iter()
        .map(|c| c["issue_id"].as_i64().unwrap())
        .collect();
    assert!(ids.contains(&leaf.id) && ids.contains(&child.id), "{ids:?}");
    assert!(
        !ids.contains(&review.id) && !ids.contains(&busy.id) && !ids.contains(&parent.id),
        "非候选被过滤: {ids:?}"
    );
    for c in cands {
        assert!(
            c["target"].as_str().unwrap().contains("无匹配"),
            "离线无目标: {c}"
        );
        assert!(c["match_detail"].is_string(), "{c}");
    }

    // ② 冻结 + dry_run → 预览不落副作用（冻结先行段 dry_run 臂）
    store.set_project_conflict_frozen(proj.id, true).unwrap();
    let out2 = super::project_resume(
        &store,
        &super::dispatch::matcher_candidates(&store, &cluster),
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        None,
        proj.id,
        true,
        &actor,
    )
    .await
    .unwrap();
    assert_eq!(out2["frozen"], serde_json::json!(true), "{out2}");
    assert!(out2.get("candidates").is_none(), "冻结预览无候选: {out2}");

    // ③ 冻结 + 执行 + 钩子保留冻结 → 补合并再冲突 → 重新冻结回人工
    let out3 = super::project_resume(
        &store,
        &super::dispatch::matcher_candidates(&store, &cluster),
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        None,
        proj.id,
        false,
        &actor,
    )
    .await
    .unwrap();
    assert_eq!(out3["resumed"], serde_json::json!(false), "{out3}");
    assert_eq!(out3["frozen"], serde_json::json!(true));
    assert_eq!(
        out3["replay"]["unfrozen"],
        serde_json::json!(true),
        "钩子回放摘要随冻结响应披露"
    );

    // ④ 钩子解冻 → 走完整恢复：候选 1、离线无目标 → failed 行；
    // conflict_replay 披露。
    unfreeze.store(true, std::sync::atomic::Ordering::SeqCst);
    let out4 = super::project_resume(
        &store,
        &super::dispatch::matcher_candidates(&store, &cluster),
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        None,
        proj.id,
        false,
        &actor,
    )
    .await
    .unwrap();
    assert_eq!(out4["dry_run"], serde_json::json!(false));
    assert_eq!(out4["dispatched"], serde_json::json!(0));
    assert_eq!(out4["total_candidates"], serde_json::json!(2));
    assert_eq!(out4["failed"].as_array().unwrap().len(), 2, "{out4}");
    assert!(
        out4["conflict_replay"].is_object(),
        "回放摘要随响应披露: {out4}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_sweep_and_rebalance_offline_arms() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-sweep");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let cluster = offline_cluster(&dir, "node-a");
    let actor = Actor::admin("agt");
    // planner 来源叶子（停车场粗筛命中：origin_type=planner）
    let parked = store
        .create_issue(nemesis_board::NewIssue {
            title: "planner 叶子".into(),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: "planner".into(),
                origin_id: "NB-1".into(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        store.list_dispatch_park_candidates().unwrap(),
        vec![parked.id]
    );

    // sweep：候选 1、无在线节点派不出去（两种 notify 形态都走）
    let (n, d, _f) =
        super::sweep_parked_dispatches_with_config(None, &store, &cluster, &actor, true);
    assert_eq!((n, d), (1, 0), "候选 1、离线派发 0");
    let (n2, d2, _) =
        super::sweep_parked_dispatches_with_config(None, &store, &cluster, &actor, false);
    assert_eq!((n2, d2), (1, 0));

    // 重平衡早退臂（B1.4 后 cap 由 backend 问询：测试环境无 live config
    // → 集群 backend 兜底 cap=1，与旧显式 cfg=1 同值；cap=0 早退臂在
    // 测试环境不可达——0=不限只有 live config 能表达）。
    // ① 队列空 → 0
    assert_eq!(
        super::rebalance_queued_to_worker(&store, &cluster, "node-a", &actor).await,
        0
    );
    // ② 目标已满载（node-a 在途 1 ≥ cap 1）→ 0
    store
        .try_claim_dispatch("agt-task-a1", parked.id, "node-a", &actor)
        .unwrap();
    assert_eq!(
        super::rebalance_queued_to_worker(&store, &cluster, "node-a", &actor).await,
        0
    );
    // ③ 排队队列为空（排除目标自身后）→ 0
    assert_eq!(
        super::rebalance_queued_to_worker(&store, &cluster, "node-a", &actor).await,
        0
    );
    // ④ 有排队单（node-b 在途）但目标不在在线候选 → 0
    let moved = store
        .create_issue(nemesis_board::NewIssue {
            title: "被偷单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .try_claim_dispatch("agt-task-b1", moved.id, "node-b", &actor)
        .unwrap();
    assert_eq!(
        super::rebalance_queued_to_worker(&store, &cluster, "node-zzz", &actor).await,
        0,
        "目标无候选（不在线）"
    );
    // ⑤ 目标在线候选存在但 RPC client 缺失（离线集群）→ 0
    //    （先解除 ② 的在途占用让 cap 闸放行——否则 cap=1 先拦，命中
    //    不到 RPC client 臂。）
    store.cancel_dispatch("agt-task-a1", &actor).unwrap();
    assert_eq!(
        super::rebalance_queued_to_worker(&store, &cluster, "node-a", &actor).await,
        0,
        "RPC client 缺失臂"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn agt_issue_cancel_with_dispatch_cascades_union_edges() {
    let dir = unique_dir("agt-cancel");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let cluster = offline_cluster(&dir, "node-a");
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        Some(cluster),
        None,
        None,
    );
    let actor = Actor::admin("agt");

    // root（有在途派发）→ child（父子边 + 在途派发）；done2（终态跳过）；
    // dep（依赖边）
    let root = store
        .create_issue(nemesis_board::NewIssue {
            title: "取消根".into(),
            ..Default::default()
        })
        .unwrap();
    let child = store
        .create_issue(nemesis_board::NewIssue {
            title: "连带子单".into(),
            parent_issue_id: Some(root.id),
            ..Default::default()
        })
        .unwrap();
    let done2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "已完不连带".into(),
            parent_issue_id: Some(root.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(done2.id, IssueStatus::Done, &actor)
        .unwrap();
    let dep = store
        .create_issue(nemesis_board::NewIssue {
            title: "依赖死链".into(),
            ..Default::default()
        })
        .unwrap();
    store.set_issue_dependencies(dep.id, &[root.id]).unwrap();
    // 在途派发：root 与 child 各一
    store
        .try_claim_dispatch("agt-task-root", root.id, "node-b", &actor)
        .unwrap();
    store
        .try_claim_dispatch("agt-task-child", child.id, "node-b", &actor)
        .unwrap();

    let out = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": root.id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["cancelled"], serde_json::json!(true));
    assert!(
        out["task_id"].is_string(),
        "有在途派发的取消披露 task_id: {out}"
    );
    // 级联清单：父子边（child）+ 依赖边（dep）；done2 终态不连带
    let cascaded = out["cascade_blocked"].as_array().unwrap();
    assert_eq!(cascaded.len(), 2, "{out}");
    assert_eq!(
        store.get_issue(child.id).unwrap().status,
        IssueStatus::Blocked
    );
    assert_eq!(
        store.get_issue(dep.id).unwrap().status,
        IssueStatus::Blocked
    );
    assert_eq!(store.get_issue(done2.id).unwrap().status, IssueStatus::Done);
    // 在途派发连带取消
    assert!(store.get_active_dispatch(child.id).unwrap().is_none());
    assert!(store.get_active_dispatch(root.id).unwrap().is_none());
    // 级联留痕评论
    let comments = store.list_comments(child.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("阻塞等待恢复")),
        "{comments:?}"
    );
    // 重复取消：已 cancelled → 幂等（不走转移，不再级联出新单）
    let out2 = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": root.id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out2["cancelled"], serde_json::json!(true));
    assert_eq!(
        out2["cascade_blocked"].as_array().unwrap().len(),
        0,
        "全终态后无新连带"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// AGT 覆盖率批次附录三：基线下发（BASELINE_PUSHER 通路）。
// push_dispatch_baseline 五Outcome × 传输四形态；OnceLock 进程级唯一安装，
// transport 行为由 AtomicU8 现场切换（安装一次，段内变轨）。
// block_in_place 要求 multi_thread runtime。
// ===========================================================================

/// 传输 mock：mode 0=dedup（对端已有同档） 1=no handler 错误 2=普通错误
/// 3=over_limit 状态回复。
#[cfg(feature = "cluster")]
struct AgtPushTransport {
    mode: Arc<std::sync::atomic::AtomicU8>,
}

#[cfg(feature = "cluster")]
#[async_trait::async_trait]
impl nemesis_cluster::outbox::TransferTransport for AgtPushTransport {
    async fn call(
        &self,
        _peer: &str,
        _action: &str,
        _payload: serde_json::Value,
        _timeout: std::time::Duration,
    ) -> Result<serde_json::Value, String> {
        match self.mode.load(std::sync::atomic::Ordering::SeqCst) {
            1 => Err("no handler for transfer.begin".to_string()),
            2 => Err("boom".to_string()),
            3 => Ok(serde_json::json!({ "status": "over_limit" })),
            _ => Ok(serde_json::json!({ "status": "dedup" })),
        }
    }
}

#[cfg(feature = "cluster")]
#[tokio::test(flavor = "multi_thread")]
async fn agt_push_dispatch_baseline_paths() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-baseline");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let actor = Actor::admin("agt");

    // 未冻结项目 + 带文件的目录（init commit 收进树 → staging 非空）
    let proj_dir = dir.join("repo");
    std::fs::create_dir_all(&proj_dir).unwrap();
    std::fs::write(proj_dir.join("README.md"), "baseline v1\n").unwrap();
    let proj = store
        .create_project(
            "基线项目",
            "",
            None,
            "",
            "",
            Some(proj_dir.to_str().unwrap()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let mk = |title: &str, pid: Option<i64>| nemesis_board::NewIssue {
        title: title.to_string(),
        project_id: pid,
        ..Default::default()
    };
    let with_proj = store.create_issue(mk("带项目", Some(proj.id))).unwrap();
    let no_proj = store.create_issue(mk("无项目", None)).unwrap();
    // 「幽灵项目」引用（存量态）：引用完整性闸后 create 已
    // 不接受不存在的 project_id——先建真实项目再直连 SQLite 删行复刻存量
    // 数据形态（push_dispatch_baseline 的 get_project Err 防御臂只对存量
    // 幽灵行有意义）。
    let ghost_proj = store
        .create_project(
            "将被删的项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let ghost_issue = store
        .create_issue(mk("幽灵项目", Some(ghost_proj.id)))
        .unwrap();
    {
        let conn = rusqlite::Connection::open(dir.join("board.db")).unwrap();
        conn.execute("DELETE FROM project WHERE id = ?1", [ghost_proj.id])
            .unwrap();
    }

    // ① pusher 未安装（OnceLock 先装先赢——本测试必须在安装前覆盖此臂）
    // 双档拍板：项目钉集群档——⑩⑪ 走 dispatch_issue_core 显式非本地词
    // 目标，默认本地档会在档位预检被 loud 拒。
    store
        .set_project_execution(proj.id, ExecutionTier::Cluster)
        .unwrap();
    let out =
        super::push_dispatch_baseline(&store, with_proj.project_id, "agt-baseline-0", "node-b");
    assert_eq!(out.unwrap(), None, "未安装 pusher = 直通");

    // 安装（mode 0=dedup；护栏 0=不限，AtomicU64 现场切换）
    let mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
    let limit = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let installed = super::install_baseline_pusher(Arc::new(super::BaselinePusher {
        transport: Arc::new(AgtPushTransport { mode: mode.clone() }),
        source_node_id: "node-a".to_string(),
        max_bytes: Box::new({
            let limit = limit.clone();
            move || limit.load(std::sync::atomic::Ordering::SeqCst)
        }),
    }));
    assert!(installed, "本测试是进程内唯一安装点");

    // ② 无 project_id → 直通
    let out = super::push_dispatch_baseline(&store, no_proj.project_id, "agt-baseline-1", "node-b");
    assert_eq!(out.unwrap(), None);

    // ③ project_id 指向已删除项目（存量幽灵行）→ get_project Err 中止派发
    let out =
        super::push_dispatch_baseline(&store, ghost_issue.project_id, "agt-baseline-2", "node-b");
    assert!(out.is_err(), "幽灵项目必须中止: {out:?}");

    // ④ 项目无 directory → 直通
    let plain_proj = store
        .create_project(
            "无目录项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let plain_issue = store
        .create_issue(mk("无目录", Some(plain_proj.id)))
        .unwrap();
    let out =
        super::push_dispatch_baseline(&store, plain_issue.project_id, "agt-baseline-3", "node-b");
    assert_eq!(out.unwrap(), None);

    // ⑤ dedup → Delivered → 基线落账（40 位 HEAD commit）
    let out =
        super::push_dispatch_baseline(&store, with_proj.project_id, "agt-baseline-5", "node-b");
    let commit = out.unwrap().expect("dedup 应返回基线 commit");
    assert_eq!(commit.len(), 40, "{commit}");

    // ⑤b BUG 2026-12-05 基线空树回归锁：登记**后**写入的文件必须进派发
    // 基线（登记建仓抢跑首 commit 时目录只有投影件 → 空树 HEAD；旧语义
    // ensure-only 不落定 → 登记后文件永不进 HEAD → 导出空树 →
    // NothingToSend → worker 空工作副本开跑 edit_file File not found）。
    std::fs::write(proj_dir.join("late.h"), "late baseline\n").unwrap();
    let out =
        super::push_dispatch_baseline(&store, with_proj.project_id, "agt-baseline-5b", "node-b");
    let commit2 = out.unwrap().expect("登记后新增文件应补录落定");
    assert_ne!(
        commit2, commit,
        "补录必须推进 HEAD（旧缺陷 = 原样复用空树 commit）"
    );
    {
        let late_export = dir.join("agt-baseline-5b-export");
        let (count, _) =
            nemesis_board::git_repo::export_head_tree(&proj_dir, &late_export).unwrap();
        assert_eq!(count, 2, "HEAD 树 = README.md + late.h（投影件被排除）");
        assert!(
            late_export.join("late.h").exists(),
            "登记后新增文件必须在基线导出内"
        );
        assert!(
            late_export.join("README.md").exists(),
            "登记前文件照常在基线"
        );
        let _ = std::fs::remove_dir_all(&late_export);
    }
    // 幂等：工作集无新增的二次派发不产空 commit（HEAD 不动）。
    let out =
        super::push_dispatch_baseline(&store, with_proj.project_id, "agt-baseline-5c", "node-b");
    assert_eq!(
        out.unwrap().as_deref(),
        Some(commit2.as_str()),
        "幂等派发不得移动 HEAD"
    );

    // ⑥ 本地护栏（max_bytes=1 < 文件字节）→ 不出网直接 Overlimit
    limit.store(1, std::sync::atomic::Ordering::SeqCst);
    let out =
        super::push_dispatch_baseline(&store, with_proj.project_id, "agt-baseline-6", "node-b");
    let err = out.unwrap_err();
    assert!(err.contains("超护栏"), "{err}");
    limit.store(0, std::sync::atomic::Ordering::SeqCst);

    // ⑦ 对端 over_limit 状态 → 诚实弃派
    mode.store(3, std::sync::atomic::Ordering::SeqCst);
    let out =
        super::push_dispatch_baseline(&store, with_proj.project_id, "agt-baseline-7", "node-b");
    assert!(out.unwrap_err().contains("超护栏"));

    // ⑧ 传输 Err 含 no handler → 版本升级提示
    mode.store(1, std::sync::atomic::Ordering::SeqCst);
    let out =
        super::push_dispatch_baseline(&store, with_proj.project_id, "agt-baseline-8", "node-b");
    let err = out.unwrap_err();
    assert!(
        err.contains("no handler") && err.contains("版本过旧"),
        "{err}"
    );

    // ⑨ 传输普通 Err → 原样透传（无升级提示）
    mode.store(2, std::sync::atomic::Ordering::SeqCst);
    let out =
        super::push_dispatch_baseline(&store, with_proj.project_id, "agt-baseline-9", "node-b");
    let err = out.unwrap_err();
    assert!(err.contains("boom") && !err.contains("版本过旧"), "{err}");

    // ⑩ 完整派发管线带基线：dedup 模式恢复 → 基线成功后照走同步管线
    //    （submit → claim + 状态推进；连接失败在 spawn 内异步终结）。
    let cluster = offline_cluster(&dir, "node-a");
    // 派发目标校验前置：node-b 须在注册表（否则归一化处被拒）。RPC
    // client 前置检查要求注入可用 client 才能走到完整管线。
    cluster.register_node(nemesis_cluster::types::ExtendedNodeInfo {
        base: nemesis_cluster::types::NodeInfo {
            id: "node-b".into(),
            name: "Node-B".into(),
            role: nemesis_cluster::types::NodeRole::Worker,
            // 哑对端 listener：同步断言窗口内 connect/ACK 都不终结（不可
            // 路由地址的 connect 失败快慢随主机路由环境漂移，竞态不可接受）。
            address: silent_peer_addr(),
            category: "development".into(),
            last_seen: chrono::Local::now().to_rfc3339(),
        },
        status: nemesis_cluster::types::NodeStatus::Online,
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    mode.store(0, std::sync::atomic::Ordering::SeqCst);
    // 哑 client 会派生「peer unresolvable」瞬时 Err → spawn 内回滚与同步
    // 断言竞态——本测试是 multi_thread，必须给可解析到哑对端的 client。
    inject_silent_peer_client(&cluster, &[("node-b", silent_peer_addr())]);
    super::dispatch_issue_core(&store, Some(&cluster), with_proj.id, "node-b", &actor, None)
        .unwrap();
    assert!(
        store.get_active_dispatch(with_proj.id).unwrap().is_some(),
        "基线成功后 claim 已落定"
    );
    assert_eq!(
        store.get_issue(with_proj.id).unwrap().status,
        IssueStatus::InProgress
    );

    // ⑪ 已是 in_progress 的单再派 → 状态推进 else 臂（跳过转移）+ 基线
    //    重推幂等（dedup 覆盖同 task 行）。
    let second = store.create_issue(mk("第二条", Some(proj.id))).unwrap();
    store
        .transition_issue(second.id, IssueStatus::InProgress, &actor)
        .unwrap();
    super::dispatch_issue_core(&store, Some(&cluster), second.id, "node-b", &actor, None).unwrap();
    assert_eq!(
        store.get_issue(second.id).unwrap().status,
        IssueStatus::InProgress,
        "已是 in_progress 不重复转移"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// 覆盖率补批：board.rs 末批 miss 收口。
// 纯函数臂 / 派发正路径（离线 cluster + 注入 RPC client）/ 重平衡搬运环 /
// sweep 失败计数 / spawned plan 链 / handler 杂项臂。失败注入臂（基线下发
// Err、claim 竞态、状态转移回滚、estop 全局 engaged 装配）保持不测，与
// 既有纪律一致。
// ===========================================================================

/// 给离线 cluster 注入空 RPC client（resolver:None → spawn 体内 dispatch()
/// 瞬时「peer unresolvable」Err → 回滚）。**只用于 current_thread 测试**：
/// spawn 体在断言窗口内不被调度（运行时关闭时丢弃未执行任务），同步断言
/// 看到的都是 pre-rollback 状态；multi_thread 测试必须改用
/// `inject_silent_peer_client`（回滚会并发跑，哑 client 会竞态）。
#[cfg(feature = "cluster")]
fn w5_inject_rpc(cluster: &nemesis_cluster::cluster::Cluster) {
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
}

/// 让一个 worker 节点上线（生产路径 = merge_real_node_info；tags/caps
/// 可空，供渲染「—」/空 caps 分支）。
#[cfg(feature = "cluster")]
fn w5_online_peer(
    cluster: &nemesis_cluster::cluster::Cluster,
    id: &str,
    tags: &[&str],
    caps: &[&str],
) {
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: id.to_string(),
        name: format!("{id}-name"),
        address: "127.0.0.1:19999".to_string(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".to_string(),
        capabilities: caps.iter().map(|s| (*s).to_string()).collect(),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".to_string(),
        build: String::new(),
        security_level: None,
    });
}

/// BOARD_ESTOP 槽装配（467-469）：未 engaged 态装配 = 行为中立（纯判定
/// 函数已钉 released 不冻结）；重复装配被 OnceLock 诚实拒绝。附带钉
/// build_dispatch_prompt 的非空描述段（225）。
#[cfg(feature = "cluster")]
#[test]
fn w5_estop_slot_install_and_prompt_description_arm() {
    // 槽可能被先跑的并行测试占掉（OnceLock）——两次装配至多一次 true，
    // 重复装配必须被诚实拒绝。
    let first = super::install_board_estop(Arc::new(nemesis_agent::estop::EstopState::new()));
    let second = super::install_board_estop(Arc::new(nemesis_agent::estop::EstopState::new()));
    assert!(
        !(first && second),
        "OnceLock 装配：第二次必须失败（两者皆未 engaged，行为中立）"
    );

    // 派发 prompt：非空 description 走「## 描述」正文段（225）。
    let mut issue = bare_issue(None, &[]);
    issue.description = "先跑回归再改实现".to_string();
    let prompt = nemesis_workflow_core::dispatch::build_dispatch_prompt(
        &issue,
        None,
        Some("评审意见：补边界用例"),
        Some("经验：先写测试"),
        None,
        None,
    );
    assert!(
        prompt.contains("## 背景") && prompt.contains("先跑回归再改实现"),
        "{prompt}"
    );
    assert!(
        prompt.contains("上轮验收意见") && prompt.contains("评审意见：补边界用例"),
        "{prompt}"
    );
    assert!(prompt.contains("经验：先写测试"), "{prompt}");
}
/// confirm_plan：空标题子单（绕过 parse_plan 直构）→ 落库 `?` 诚实失败；
/// 合法子单 + 匹配 peer 在线 → 派发波 Ok(Some) 计入 dispatched，依赖未
/// 满足的子单 deferred、父单 in_progress。
/// 档位钉法（BUG-20261202-019）：双档拍板（e4b524ee4）后默认档 = 本地，
/// 无项目归属子单走 self 本地臂（测试二进制无本地执行器装配 = 诚实
/// Err）——本测断言的是**集群匹配器发车波**，父单挂 Cluster 档项目钉住
/// 集群臂（项目档 > 默认档），与出生时（默认集群档）语义等价。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_confirm_plan_empty_title_err_and_dispatch_wave() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-confirm");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("w5");
    // 集群档项目：子单随父单继承 project_id → 生效档 = 项目档 Cluster。
    let pid = store
        .create_project(
            "确认父单项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    store
        .set_project_execution(pid, nemesis_board::models::ExecutionTier::Cluster)
        .unwrap();
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "确认父单".into(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();

    let bad = nemesis_board::PlannedSubIssue {
        title: "   ".into(),
        description: String::new(),
        required_role: String::new(),
        required_tags: Vec::new(),
        required_profession: String::new(),
        required_backend: String::new(),
        required_capabilities: vec![],
        acceptance_criteria: String::new(),
        depends_on: Vec::new(),
        milestone: false,
    };
    let err =
        super::confirm_plan(&store, &[], &no_backend, &parent, vec![bad], &actor, &[]).unwrap_err();
    assert!(err.contains("title must not be empty"), "{err}");

    let cluster = offline_cluster(&dir, "w5-coord");
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-py", &["python"], &[]);
    let out = super::confirm_plan(
        &store,
        &super::dispatch::matcher_candidates(&store, &cluster),
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        &parent,
        vec![sub("子甲", vec![]), sub("子乙", vec![0])],
        &actor,
        &[],
    )
    .unwrap();
    assert_eq!(out["dispatched"], serde_json::json!(1), "{out}");
    assert_eq!(out["deferred"].as_array().unwrap().len(), 1);
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::InProgress,
        "首派 → 父单联动 in_progress"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 修复6 confirm 级防御归一：绕过 parse_plan 直构 PlannedSubIssue（旧快照
/// 重放/手工 confirm 路径）带 required_backend="Process" → 落库归一为 None
/// （process 与空串同义，全节点默认执行形态不是闸值）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_confirm_plan_normalizes_process_backend_to_none() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-confirm-norm");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("w5n");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "归一父单".into(),
            ..Default::default()
        })
        .unwrap();
    let cluster = offline_cluster(&dir, "w5n-coord");
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-py", &["python"], &[]);
    let mut raw = sub("归一子单", vec![]);
    raw.required_backend = "  Process  ".into();
    let out = super::confirm_plan(
        &store,
        &super::dispatch::matcher_candidates(&store, &cluster),
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        &parent,
        vec![raw],
        &actor,
        &[],
    )
    .unwrap();
    let _ = &out;
    let child = store
        .list_issues(&Default::default())
        .unwrap()
        .into_iter()
        .find(|i| i.title == "归一子单")
        .expect("子单必须已落库");
    assert!(
        child.required_backend.is_none(),
        "process 必须在 confirm 归一为 None：{:?}",
        child.required_backend
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 闸臂集：在途派发重复派发暂缓（1847-1849）；兄弟有在途 → 父单不转
/// 受阻（2043-2049）；无子单 sync 幂等（2538-2540）；级联阻塞根缺失早退
/// （2736-2739）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_gates_active_dispatch_stalled_parent_childless_cascade() {
    let dir = unique_dir("w5-gates");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("w5");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "闸父单".into(),
            ..Default::default()
        })
        .unwrap();
    let a = planner_child(&store, parent.id, "子A", vec![]);
    let b = planner_child(&store, parent.id, "子B", vec![]);

    // 已有在途派发 → Ok(None)（1847-1849）。
    store
        .insert_dispatch("w5-t-a", a.id, "node-x", &actor)
        .unwrap();
    assert_eq!(
        super::dispatch_subissue_auto_with_config(None, &store, None, a.id, &actor, false).unwrap(),
        None
    );

    // 兄弟有在途 → all_unstarted=false → 父单保持 backlog（2047-2049）。
    nemesis_workflow_core::dispatch::mark_parent_blocked_if_stalled(&store, &b, &actor);
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::Backlog,
        "链上还有在途单，父单不得转受阻"
    );

    // 无子单 sync：Ok 幂等（子树空早退）。
    super::sync_parent_status(&store, b.id, &actor).unwrap();

    // 级联阻塞：根单不存在 → 空列表早退。
    assert!(super::cascade_block_dependents(&store, None, 999_999, &actor).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 匹配器臂（2317-2325 / 2480-2481）：词表外角色（qa）转标签语义参与
/// 匹配——qa 标签节点上线即命中；空 tags 候选的失败明细显示「—」。
#[cfg(feature = "cluster")]
#[test]
fn w5_rank_out_of_vocab_role_and_empty_tags_detail() {
    let dir = unique_dir("w5-rank");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let cluster = offline_cluster(&dir, "w5-rank-c");

    // 无候选：角色归一照常返回空。（④-g：web rank 适配器退役，改走
    // matcher_candidates + core 直通——同一候选投影 + 同一决策内核。）
    let candidates = super::dispatch::matcher_candidates(&store, &cluster);
    assert!(
        nemesis_workflow_core::selector::rank_dispatch_candidates(
            &store,
            &candidates,
            &bare_issue(Some("qa"), &[])
        )
        .is_empty()
    );

    // qa 标签节点上线 → 转标签后命中。
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-qa", &["qa"], &[]);
    let candidates = super::dispatch::matcher_candidates(&store, &cluster);
    let ranked = nemesis_workflow_core::selector::rank_dispatch_candidates(
        &store,
        &candidates,
        &bare_issue(Some("qa"), &[]),
    );
    assert_eq!(ranked, vec!["node-qa".to_string()], "{ranked:?}");

    // 明细：候选无 tags → 段位显示「—」。
    let detail = super::match_failure_detail(
        &bare_issue(Some("qa"), &[]),
        &[cand("node-empty", "worker", &[])],
    );
    assert!(detail.contains("—"), "{detail}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261120-042 回归锁：词表判断小写归一。角色词带大写（"Worker"——
/// planner LLM 输出大小写不受控）此前被误判词表外转标签：严格匹配全灭 +
/// 松弛丢标签后 role=None（coordinator 可接 worker 任务，角色纪律静默旁
/// 路）；而认领闸与 rank_peers 角色比对都是大小写不敏感——同一输入派发面
/// 与认领面语义劈叉。修复后 "Worker" = 角色 Some("worker")，纯角色命中。
#[cfg(feature = "cluster")]
#[test]
fn w5_rank_in_vocab_role_capitalized_is_role_not_tag() {
    let dir = unique_dir("w5-rank-case");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let cluster = offline_cluster(&dir, "w5-rank-case-c");

    // worker 节点无任何 tags：issue 要求 "Worker"（大写）——修复前被转成
    // 标签 "Worker" 全灭；修复后按角色命中（rank_peers 角色比对双侧小写）。
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-w", &[], &[]);
    let candidates = super::dispatch::matcher_candidates(&store, &cluster);
    let ranked = nemesis_workflow_core::selector::rank_dispatch_candidates(
        &store,
        &candidates,
        &bare_issue(Some("Worker"), &[]),
    );
    assert_eq!(
        ranked,
        vec!["node-w".to_string()],
        "大写词表内角色必须按角色匹配而非转标签：{ranked:?}"
    );

    // 明细镜像：coordinator 候选报 role≠worker（角色语义），不得报
    // 「缺标签 worker」（标签语义 = 词表误判形态）。
    let detail = super::match_failure_detail(
        &bare_issue(Some("Worker"), &[]),
        &[cand("node-c", "coordinator", &[])],
    );
    assert!(detail.contains("role≠worker"), "{detail}");
    assert!(!detail.contains("缺标签"), "{detail}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 自动派发内核（2914-2943）：assignee=Worker 但 assignee_id 缺失 →
/// false（2918-2920）；正常指派 + peer 在线 + RPC client → 派出返回
/// true（2921-2927）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_auto_dispatch_without_id_false_then_ok_true() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-autodisp");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("w5");
    let cluster = offline_cluster(&dir, "w5-ad-c");
    let cfg = nemesis_config::BoardFlagConfig {
        auto_dispatch: true,
        ..Default::default()
    };

    // assignee_id 缺失（store 层拒绝该形态，直构 issue 绕过）。
    let mut ghost = bare_issue(None, &[]);
    ghost.assignee = Some(AssignmentType::Worker);
    assert!(!super::auto_dispatch_with_config(
        Some(&cfg),
        &store,
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        &ghost,
        &actor
    ));

    // 正常：worker 指派 + peer 在线 → 派出。
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-py", &[], &[]);
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "自动派发单".into(),
            assignee: Some(AssignmentType::Worker),
            assignee_id: Some("node-py".into()),
            ..Default::default()
        })
        .unwrap();
    // 双档拍板：钉集群档——默认本地档 + 非本地词显式指派在档位预检被
    // loud 拒，本测试要验的是在线 peer 自动派发正路径。
    store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    assert!(super::auto_dispatch_with_config(
        Some(&cfg),
        &store,
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        &issue,
        &actor
    ));
    assert_eq!(
        store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// autopilot（2991-2995 / 3053-3060）：target 非空模板预指派 worker；
/// 触发时集群缺 RPC client → 建单后派发失败诚实 map_err 透出（3058-3059）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_autopilot_target_assignee_and_fire_dispatch_fail() {
    let dir = unique_dir("w5-ap-target");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("w5");
    let ap = store
        .create_autopilot(&nemesis_board::NewAutopilot {
            mode: nemesis_board::models::AUTOPILOT_MODE_LIVE.to_string(),
            name: "带目标".to_string(),
            cron: "0 9 * * *".to_string(),
            title: "周期任务 {date}".to_string(),
            description: "w5".to_string(),
            priority: priority::MEDIUM,
            project_id: None,
            target: "node-ghost".to_string(),
            enabled: true,
            auto_plan: false,
            acceptance_criteria: None,
            session_key: None,
        })
        .unwrap();

    let ni = super::autopilot_new_issue(&ap, &actor);
    assert_eq!(ni.assignee, Some(AssignmentType::Worker));
    assert_eq!(ni.assignee_id.as_deref(), Some("node-ghost"));

    // 集群在（无 RPC client、无 peer）→ 派发核心失败 → map_err 文案。
    let cluster = offline_cluster(&dir, "w5-ap-c");
    let err = super::fire_autopilot(
        &store,
        &|t: &str| super::dispatch::resolve_remote_backend(t, Some(&cluster), &store),
        &ap,
        &actor,
        None,
    )
    .unwrap_err();
    assert!(err.contains("已创建但派发失败"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// disarm（3324-3336）：job_id 指向幽灵 job → remove_job false WARN 臂；
/// cron 锁被毒化 → poisoned WARN 臂。摘除是 best-effort，两臂都不 panic。
#[cfg(feature = "cluster")]
#[test]
fn w5_disarm_ghost_job_and_poisoned_lock() {
    let dir = unique_dir("w5-disarm");
    let cron = Arc::new(std::sync::Mutex::new(nemesis_cron::CronService::new(
        &dir.join("cron.db").to_string_lossy(),
    )));
    let svc_store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(svc_store.clone(), NodeRole::Coordinator),
        None,
        None,
        Some(cron.clone()),
    );
    let store = store_of(&ctx);

    // 幽灵 job：登记 id 在 cron 里不存在 → remove_job false。
    let mut ap = p3_ap(&store, "w5-disarm", false);
    ap.cron_job_id = Some("ghost-job".to_string());
    super::disarm_autopilot_job(&ctx, &ap);

    // 毒化：子线程持锁 panic → Mutex 中毒；disarm 走 Err WARN 臂。
    let poison = cron.clone();
    let _ = std::thread::spawn(move || {
        let _g = poison.lock().unwrap();
        panic!("poison cron lock");
    })
    .join();
    let mut ap2 = p3_ap(&store, "w5-disarm-2", false);
    ap2.cron_job_id = Some("ghost-job-2".to_string());
    super::disarm_autopilot_job(&ctx, &ap2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// issue.dispatch 正路径（316-322）：显式 target + peer 在线 + RPC
/// client → Ok(Some) 响应带 task_id、单转 in_progress、指派回填（762-771）；
/// RPC spawn 体对不可达对端诚实终结（⛔ 派发失败评论 + FAILED）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_issue_dispatch_success_via_handler() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-dispatch-ok");
    let cluster = offline_cluster(&dir, "w5-d-c");
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-py", &[], &[]);
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        Some(cluster),
        None,
        None,
    );
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "派发正路径".into(),
            ..Default::default()
        })
        .unwrap();
    // 双档拍板：钉集群档——默认本地档 + 非本地词显式目标在档位预检被
    // loud 拒，本测试要验的是显式 target 派发正路径 + 失败回退链。
    store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &Actor::admin("w5"))
        .unwrap();
    let out = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": issue.id, "target": "node-py" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["dispatched"], serde_json::json!(true), "{out}");
    assert!(!out["task_id"].as_str().unwrap().is_empty());
    // 乐观状态断言（时序诚实化，BUG-20261125-063）：dispatch core 移
    // spawn_blocking 后，await 窗口让 RPC 分离失败体（对端不可达秒拒）的
    // 回退有机会先于本断言落定——两种序都合法：未见 ⛔ 评论 = 断言乐观
    // InProgress + 指派回填；已见 = 断言已回退终态。完整回退链由下方
    // 轮询 + 终态断言覆盖，两分支最终收敛一致。
    let rolled_back_early = store
        .list_comments(issue.id)
        .unwrap()
        .iter()
        .any(|c| c.content.contains("⛔ 派发失败"));
    let issue_now = store.get_issue(issue.id).unwrap();
    if rolled_back_early {
        assert_eq!(
            issue_now.status,
            IssueStatus::Backlog,
            "回退已先行落定则应为派发前状态"
        );
        assert_eq!(issue_now.assignee_id, None, "回退已先行落定则指派应已恢复");
    } else {
        assert_eq!(issue_now.status, IssueStatus::InProgress);
        // 派发即指派回填。
        assert_eq!(
            store.get_issue(issue.id).unwrap().assignee_id.as_deref(),
            Some("node-py")
        );
    }

    // RPC spawn 体：对端不可达 → finish_dispatch FAILED + ⛔ 评论（有界
    // 轮询等它落定）。
    let mut saw_fail = false;
    for _ in 0..60 {
        if store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("⛔ 派发失败"))
        {
            saw_fail = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(saw_fail, "RPC spawn 体失败终结应落 ⛔ 评论");
    // 失败分类：不可达对端 → 评论带 [节点不可达] 标签。
    let fail_comment = store
        .list_comments(issue.id)
        .unwrap()
        .into_iter()
        .find(|c| c.content.contains("⛔ 派发失败"))
        .map(|c| c.content)
        .unwrap_or_default();
    assert!(
        fail_comment.contains("[节点不可达]"),
        "失败评论必须带分类标签：{fail_comment}"
    );
    // 送达失败 = 任务从未开始 → 状态回退派发前值 +
    // 指派恢复 + dispatch_rolled_back 审计（rollback 在 ⛔ 评论之前执行，
    // 评论已现即回退已落定，无需再轮询）。
    let rolled = store.get_issue(issue.id).unwrap();
    assert_eq!(
        rolled.status,
        IssueStatus::Backlog,
        "送达失败应回退到派发前状态"
    );
    assert_eq!(rolled.assignee_id, None, "指派应恢复派发前值（无指派）");
    assert!(
        store
            .list_activity(issue.id)
            .unwrap()
            .iter()
            .any(|a| a.action == "dispatch_rolled_back"),
        "回退必须落 dispatch_rolled_back 审计"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 重平衡（2153-2268）：空队列早退（2175-2176）→ 非超载源跳过
/// （2196-2198）→ 超载源（在途 2 > cap 1）队首搬给空闲目标：旧排队单
/// cancel + 重派成功 + ↳ 评论（2191-2266）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_rebalance_moves_queued_from_overloaded_worker() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-rebalance");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let actor = Actor::admin("w5");
    let cluster = offline_cluster(&dir, "w5-rb-c");
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-tgt", &[], &[]);
    // cap=1：B1.4 后由 backend 问询（测试环境无 live config → 兜底 1）。

    // 空队列：无处可挪（2175-2176）。
    assert_eq!(
        super::rebalance_queued_to_worker(&store, &cluster, "node-tgt", &actor).await,
        0
    );

    let mk = |t: &str| {
        store
            .create_issue(nemesis_board::NewIssue {
                title: t.into(),
                ..Default::default()
            })
            .unwrap()
    };
    let x = mk("重平衡甲");
    let y = mk("重平衡乙");
    // 双档拍板：甲钉集群档——重平衡重派走 dispatch_issue_core（显式非
    // 本地词目标），默认本地档会在档位预检被 loud 拒。
    store
        .set_issue_execution(x.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    store
        .insert_dispatch("w5-rb-x", x.id, "node-src", &actor)
        .unwrap();

    // 源在途 1 = cap → 非超载，排队单不动（2196-2198）。
    assert_eq!(
        super::rebalance_queued_to_worker(&store, &cluster, "node-tgt", &actor).await,
        0
    );

    // 源在途 2 > cap → 队首搬给 node-tgt（free=1 只搬一单）。
    store
        .insert_dispatch("w5-rb-y", y.id, "node-src", &actor)
        .unwrap();
    let moved = super::rebalance_queued_to_worker(&store, &cluster, "node-tgt", &actor).await;
    assert_eq!(moved, 1, "free=1 只搬一单");
    let comments = store.list_comments(x.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("重平衡")),
        "{comments:?}"
    );
    // 甲已重派在途（新 task 挂 node-tgt），乙排队单保留原状。
    assert!(store.has_active_dispatch(x.id).unwrap());
    assert!(store.has_active_dispatch(y.id).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

/// sweep 失败计数（2134-2140）：匹配 peer 上线但集群缺 RPC client →
/// 候选派发核心失败 → failed=1（诚实计数，不静默吞）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_sweep_counts_failed_candidate_dispatch() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    // 且首派 no_match 停车会写 HANDOFF_WORKSPACE（进程级 OnceLock，ua
    // 测试装配指向其临时目录）——不持锁会与 ua 并行互踩档案断言
    // （ua 断言读到本测试写入的 ["python"] 假红）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-sweep-fail");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("w5");
    let cluster = offline_cluster(&dir, "w5-sf-c");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "sweep 失败父单".into(),
            ..Default::default()
        })
        .unwrap();
    let a = planner_child(&store, parent.id, "子A", vec!["python".to_string()]);
    // 双档拍板：钉集群档——本地档 sweep 重试收 self 走本地面（缺 RPC
    // client 的失败语义属集群臂），本测试要验 failed 计数。
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    // 先停车（无节点）→ 候选集有它。
    super::dispatch_subissue_auto(&store, Some(&cluster), a.id, &actor, true).unwrap();
    // 匹配节点上线但**不注入** RPC client → sweep 重试走派发核心 → 失败。
    w5_online_peer(&cluster, "node-py", &["python"], &[]);
    let (cands, dispatched, failed) = super::sweep_parked_dispatches(&store, &cluster, &actor);
    assert_eq!((cands, dispatched), (1, 0));
    assert_eq!(failed, 1, "缺 RPC client 的派发失败必须入 failed 计数");
    let _ = std::fs::remove_dir_all(&dir);
}

/// issue.cancel 带在途派发 + RPC client → spawn_task_cancel 走 spawn 下行
/// 路径（2677-2691）；channel.post 带 reply_to/kind_tag（4185-4196）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_cancel_active_dispatch_spawns_rpc_and_channel_post_reply_to() {
    // cancel：在途单 + RPC client → task_cancel spawn ---
    let dir = unique_dir("w5-cancel-rpc");
    let cluster = offline_cluster(&dir, "w5-cc-c");
    w5_inject_rpc(&cluster);
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        Some(cluster),
        None,
        None,
    );
    let actor = Actor::admin("w5");
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "在途取消RPC".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("w5-task-cc", issue.id, "node-b", &actor)
        .unwrap();
    let out = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": issue.id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["cancelled"], serde_json::json!(true), "{out}");
    assert_eq!(out["task_id"], serde_json::json!("w5-task-cc"));
    assert_eq!(
        store.get_issue(issue.id).unwrap().status,
        IssueStatus::Cancelled
    );
    // 放出调度权让 cancel spawn 体出闸（终结结果不 assert——对端不可达）。
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    let _ = std::fs::remove_dir_all(&dir);

    // channel.post：reply_to + kind_tag 经桥转发 ---
    let dir2 = unique_dir("w5-channel-reply");
    let store2 = Arc::new(BoardStore::open(&dir2.join("board.db"), "NB").unwrap());
    store2.ensure_default_channels().unwrap();
    let fake = Arc::new(FakeIngress(std::sync::Mutex::new(Vec::new())));
    let ctx2 = make_ctx_with_service(
        &dir2,
        nemesis_board::BoardService::new(store2.clone(), NodeRole::Coordinator)
            .with_discussion(fake.clone()),
    );
    let cid = ctx2
        .state
        .board
        .as_ref()
        .unwrap()
        .store()
        .list_channels()
        .unwrap()[0]
        .id;
    let out = dispatch(
        &ctx2,
        "channel.post",
        serde_json::json!({
            "channel_id": cid,
            "content": "带引用的发言",
            "reply_to": 7,
            "kind_tag": "question",
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["posted"]["message_id"], serde_json::json!(42));
    {
        let calls = fake.0.lock().unwrap();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].2, cid);
        assert_eq!(calls[0].3, "带引用的发言");
    }
    let _ = std::fs::remove_dir_all(&dir2);
}

/// 本地派发（worker_id="self"）issue.cancel：spawn_task_cancel 守卫跳过
/// RPC——不产生「取消指令送达失败」误导评论（sweep 同族：对 "self"
/// 发 RPC = peer unresolvable）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_cancel_local_dispatch_skips_task_cancel_rpc() {
    let dir = unique_dir("w5-cancel-self");
    let cluster = offline_cluster(&dir, "w5-cc-s");
    w5_inject_rpc(&cluster);
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        Some(cluster),
        None,
        None,
    );
    let actor = Actor::admin("w5");
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "本地在途取消".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("local-w5-self", issue.id, "self", &actor)
        .unwrap();
    let out = dispatch(&ctx, "issue.cancel", serde_json::json!({ "id": issue.id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["cancelled"], serde_json::json!(true), "{out}");
    // 放出调度权（守卫路径不 spawn；若守卫失效，spawn 体在此窗口出闸）。
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("取消指令送达失败")),
        "本地派发取消不得产生误导性送达失败评论: {comments:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// handler 杂项臂合集：bulk_archive 非数组 ids / autopilot.create+update
/// 全字段 / comment.add parent_id / project.progress 单项目 / project.resume
/// 缺参+dry_run / estop 拒 resume / project.open_dir 缺参 / attachment 读
/// 失败 / config.get 坏 config.json。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_handler_misc_arms() {
    let dir = unique_dir("w5-misc");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);

    // bulk_archive：ids 非数组 → 解析拒绝（3613-3615）。
    let err = dispatch(
        &ctx,
        "issue.bulk_archive",
        serde_json::json!({ "ids": "nope" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("ids 应为数字数组"), "{err}");

    // autopilot.create 全字段（3639-3658）。
    let proj = store
        .create_project(
            "w5 项目",
            "desc",
            None,
            "",
            "",
            Some(&dir.join("bp-w5").to_string_lossy()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let created = dispatch(
        &ctx,
        "autopilot.create",
        serde_json::json!({
            "name": "全字段", "cron": "0 9 * * *", "title": "标题 {date}",
            "description": "描述", "priority": 1, "project_id": proj.id,
            "target": "", "enabled": true, "auto_plan": true,
            "acceptance_criteria": "报告含验收项",
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(created["autopilot"]["priority"], serde_json::json!(1));
    assert_eq!(
        created["autopilot"]["project_id"],
        serde_json::json!(proj.id)
    );
    assert_eq!(created["autopilot"]["auto_plan"], serde_json::json!(true));
    assert_eq!(
        created["autopilot"]["acceptance_criteria"],
        serde_json::json!("报告含验收项")
    );
    let ap_id = created["autopilot"]["id"].as_i64().unwrap();

    // autopilot.update 全字段（3684-3691）。
    let updated = dispatch(
        &ctx,
        "autopilot.update",
        serde_json::json!({
            "id": ap_id, "priority": 2, "target": "node-ghost",
            "auto_plan": false, "acceptance_criteria": "",
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(updated["autopilot"]["priority"], serde_json::json!(2));
    assert_eq!(updated["autopilot"]["auto_plan"], serde_json::json!(false));
    assert_eq!(
        updated["autopilot"]["target"],
        serde_json::json!("node-ghost")
    );

    // comment.add 带 parent_id（3787）。
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "评论父单".into(),
            ..Default::default()
        })
        .unwrap();
    let root = dispatch(
        &ctx,
        "comment.add",
        serde_json::json!({ "issue_id": issue.id, "content": "根评论" }),
    )
    .await
    .unwrap()
    .unwrap();
    let root_id = root["comment"]["id"].as_i64().unwrap();
    let reply = dispatch(
        &ctx,
        "comment.add",
        serde_json::json!({ "issue_id": issue.id, "content": "子评论", "parent_id": root_id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(reply["comment"]["parent_id"], serde_json::json!(root_id));

    // project.progress 带 project_id → 单项目聚合（3852-3857）。
    let prog = dispatch(
        &ctx,
        "project.progress",
        serde_json::json!({ "project_id": proj.id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(prog.is_object(), "{prog}");

    // project.resume：缺 project_id（3864-3868）；dry_run 解析臂（3869-3872）
    // → 无集群拒绝。
    let err = dispatch(&ctx, "project.resume", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(err.contains("missing field: project_id"), "{err}");
    let err = dispatch(
        &ctx,
        "project.resume",
        serde_json::json!({ "project_id": proj.id, "dry_run": true }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("集群未运行"), "{err}");

    // estop 生效 → resume 护栏拒绝（3874-3881）。
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    let mut estopped = (*ctx.state).clone();
    estopped.estop = Some(estop);
    let ctx_e = RequestContext {
        session_id: ctx.session_id.clone(),
        chat_id: ctx.chat_id.clone(),
        workspace: ctx.workspace.clone(),
        home: ctx.home.clone(),
        state: Arc::new(estopped),
        auth_method: ctx.auth_method.clone(),
    };
    let err = dispatch(
        &ctx_e,
        "project.resume",
        serde_json::json!({ "project_id": proj.id }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("急停（E-STOP）"), "{err}");

    // project.open_dir：缺 project_id（4026-4029）。
    let err = dispatch(&ctx, "project.open_dir", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(err.contains("missing field: project_id"), "{err}");

    // attachment：add 后删文件 → get 读文件失败（4090-4093）。
    let added = dispatch(
        &ctx,
        "attachment.add",
        serde_json::json!({ "issue_id": issue.id, "filename": "note.txt", "content": "aGVsbG8=" }),
    )
    .await
    .unwrap()
    .unwrap();
    let att_id = added["attachment"]["id"].as_i64().unwrap();
    std::fs::remove_dir_all(dir.join("board").join("files")).unwrap();
    let err = dispatch(&ctx, "attachment.get", serde_json::json!({ "id": att_id }))
        .await
        .unwrap_err();
    assert!(err.contains("读取附件文件失败"), "{err}");

    // config.get：home 下坏 config.json → 读取失败透传（4260-4263）。
    std::fs::write(dir.join("config.json"), "{invalid").unwrap();
    let err = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(err.contains("config.json 读取失败"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}
/// 一段拆解 spawn 经 S1 接缝（④-d）：web 臂契约 = planning 响应 + 接缝
/// 恰一次对号（链失败语义归 bot 侧 board_plan_effect 测试）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_issue_plan_spawn_seam_contract() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-plan1-fail");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtBadPlannerProvider),
        AgentConfig::default(),
    ));
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        None,
        Some(al),
        None,
    );
    let calls: Arc<std::sync::Mutex<Vec<(i64, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    effect_seams::install_plan_chain_spawn(Arc::new({
        let calls = calls.clone();
        move |req| {
            calls
                .lock()
                .unwrap()
                .push((req.issue.id, req.plan_id.clone()));
            Ok(())
        }
    }));
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "失败链单".into(),
            ..Default::default()
        })
        .unwrap();
    let out = dispatch(&ctx, "issue.plan", serde_json::json!({ "id": issue.id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["status"], serde_json::json!("planning"));
    let got = calls.lock().unwrap();
    assert_eq!(got.len(), 1, "S1 接缝应恰好调用一次: {got:?}");
    assert_eq!(got[0].0, issue.id, "接缝 issue_id 应对号: {got:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 项目自动开工经 S1 接缝（④-d）：建父单 + 接缝恰一次对号；空项目名 →
/// create_issue `?` 诚实失败且接缝零调用（3084-3148）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_project_auto_start_seam_contract() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-autostart");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        None,
        Some(al),
        None,
    );
    let calls: Arc<std::sync::Mutex<Vec<(i64, String)>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    effect_seams::install_plan_chain_spawn(Arc::new({
        let calls = calls.clone();
        move |req| {
            calls
                .lock()
                .unwrap()
                .push((req.issue.id, req.plan_id.clone()));
            Ok(())
        }
    }));
    let actor = Actor::admin("w5");
    let proj = store
        .create_project(
            "w5 开工项目",
            "desc",
            None,
            "",
            "",
            Some(&dir.join("bp-w5-start").to_string_lossy()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    // 空名 → create_issue 失败透传，接缝零调用（不发半截车）。
    let err =
        super::spawn_project_auto_start(&store, &ctx, &actor, "", "d", None, proj.id).unwrap_err();
    assert!(err.contains("title must not be empty"), "{err}");
    assert!(
        calls.lock().unwrap().is_empty(),
        "失败路径不得发车: {:?}",
        calls.lock().unwrap()
    );

    // 正常：父单建出 + S1 接缝恰一次对号。
    let issue = super::spawn_project_auto_start(
        &store,
        &ctx,
        &actor,
        "w5 开工项目",
        "desc",
        Some("有回归".to_string()),
        proj.id,
    )
    .unwrap();
    assert_eq!(issue.project_id, Some(proj.id));
    let got = calls.lock().unwrap();
    assert_eq!(got.len(), 1, "S1 接缝应恰好调用一次: {got:?}");
    assert_eq!(got[0].0, issue.id, "接缝 issue_id 应对号: {got:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261209-038：S1 接缝发车失败 → 项目照建语义——父单 Ok 返回 +
/// 系统评论留痕（此前 `.map_err(..)?` 把已建项目信息吞成裸 Err，违反
/// agent 缺席臂同款「项目已建成是事实，不因 planner 缺席回滚」哲学）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_project_auto_start_spawn_fail_degrades_with_comment() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-autostart-degrade");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        None,
        Some(al),
        None,
    );
    effect_seams::install_plan_chain_spawn(Arc::new(
        |_req| Err("LLM 端点封存（注入）".to_string()),
    ));
    let actor = Actor::admin("w5");
    let proj = store
        .create_project(
            "w5 降级项目",
            "desc",
            None,
            "",
            "",
            Some(&dir.join("bp-w5-degrade").to_string_lossy()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let issue =
        super::spawn_project_auto_start(&store, &ctx, &actor, "w5 降级项目", "desc", None, proj.id)
            .expect("发车失败必须降级 Ok（BUG-20261209-038），不得吞已建项目");
    assert_eq!(issue.project_id, Some(proj.id));
    let cms = store.list_comments(issue.id).unwrap();
    assert!(
        cms.iter().any(|c| c.content.contains("自动拆解发车失败")),
        "父单应留发车失败系统评论: {:?}",
        cms.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // 防御复位：缝恢复 no-op Ok，避免 Err 缝污染后续用例。
    effect_seams::install_plan_chain_spawn(Arc::new(|_req| Ok(())));
    let _ = std::fs::remove_dir_all(&dir);
}

/// auto_plan 发车经 S3 接缝（④-d）：web 臂契约 = ran + planning 状态 +
/// plan_id 透传（moderator 槽消费语义归 bot 侧效果层测试——double 不读槽）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_fire_autopilot_plan_chain_seam_contract() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-ap-slot");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("w5");
    let ap = p3_ap(&store, "w5-slot", true);
    let ap_ctx = super::AutoPlanContext {
        moderator_slot: Arc::new(parking_lot::RwLock::new(None)), // double 不读槽
        home: dir.clone(),
        hub: Some(Arc::new(EventHub::new())),
    };
    let fired: Arc<std::sync::Mutex<Vec<i64>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    effect_seams::install_autoplan_fire(Arc::new({
        let fired = fired.clone();
        move |req| {
            fired.lock().unwrap().push(req.issue_id);
            Ok(serde_json::json!({
                "status": "planning",
                "plan_id": "plan-seam-ap-1",
            }))
        }
    }));
    let out = super::fire_autopilot(&store, &no_backend, &ap, &actor, Some(&ap_ctx)).unwrap();
    assert_eq!(out["ran"], serde_json::json!(true), "{out}");
    assert_eq!(
        out["auto_plan"]["status"],
        serde_json::json!("planning"),
        "{out}"
    );
    assert_eq!(
        out["auto_plan"]["plan_id"],
        serde_json::json!("plan-seam-ap-1"),
        "plan_id 应透传: {out}"
    );
    let got = fired.lock().unwrap();
    assert_eq!(got.len(), 1, "S3 接缝应恰好调用一次: {got:?}");
    assert_eq!(
        got[0],
        out["issue_id"].as_i64().unwrap(),
        "接缝 issue_id 应对号: {got:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 任务资产段（328-341）：签发上下文未注入 → None 早退；注入后（无资产）
/// 渲染入口执行并诚实降级 Ok(None)——335-340 全臂执行。
#[cfg(feature = "cluster")]
#[test]
fn w5_render_assets_section_with_signing_context() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律；
    // 同步测试走 blocking_lock，无 runtime 不炸）。
    let _serial = PLAN_TEST_LOCK.blocking_lock();
    clear_plan_globals();
    let dir = unique_dir("w5-assets");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "资产单".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        nemesis_workflow_core::dispatch::render_dispatch_assets_section(&store, issue.id).unwrap(),
        None,
        "未注入 → None 早退"
    );
    store.set_asset_signing(nemesis_board::asset_token::AssetSignContext {
        secret: vec![1, 2, 3],
        node_url: Default::default(),
        node_id: "w5-node".to_string(),
    });
    assert_eq!(
        nemesis_workflow_core::dispatch::render_dispatch_assets_section(&store, issue.id).unwrap(),
        None,
        "注入后无资产 → Ok(None)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 集群专业职能框架：confirm_plan 降级评论 + required_profession 落库

/// 末轮宽和降级：downgrades 明细逐条落被降级子单的系统评论；合法职能
/// 原样落库。
#[cfg(feature = "cluster")]
#[test]
fn confirm_plan_writes_downgrade_comments_and_keeps_valid_professions() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律；
    // 同步测试走 blocking_lock，无 runtime 不炸）。
    let _serial = PLAN_TEST_LOCK.blocking_lock();
    clear_plan_globals();
    let dir = unique_dir("confirm-downgrade-comments");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "降级父单".to_string(),
            creator: nemesis_board::Actor::system("board"),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    let subs = vec![
        nemesis_board::PlannedSubIssue {
            title: "被降级子单".to_string(),
            required_profession: "BAD SLUG".to_string(),
            required_capabilities: vec![],
            ..nemesis_board::PlannedSubIssue::default()
        },
        nemesis_board::PlannedSubIssue {
            title: "合法职能子单".to_string(),
            required_profession: "dev:cpp".to_string(),
            required_capabilities: vec![],
            ..nemesis_board::PlannedSubIssue::default()
        },
    ];
    let downgrades = vec![(0usize, "BAD SLUG".to_string())];
    let out = super::confirm_plan(
        &store,
        &[], // 集群未装配 → 派发波诚实停车（不撞本断言关注点）
        &no_backend,
        &parent,
        subs,
        &nemesis_board::Actor::system("board"),
        &downgrades,
    )
    .unwrap();
    let created: Vec<i64> = out["created"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();

    // 子 0：职能置空落库 + 系统评论留痕。
    let sub0 = store.get_issue(created[0]).unwrap();
    assert_eq!(sub0.required_profession, None, "降级子单职能 = 不限");
    let comments0 = store.list_comments(created[0]).unwrap();
    assert!(
        comments0
            .iter()
            .any(|c| c.content.contains("required_profession=`BAD SLUG`")
                && c.content.contains("已降级无职能")),
        "降级评论必须落在被降级子单上: {comments0:?}"
    );

    // 子 1：合法职能原样落库、无降级评论。
    let sub1 = store.get_issue(created[1]).unwrap();
    assert_eq!(sub1.required_profession.as_deref(), Some("dev:cpp"));
    let comments1 = store.list_comments(created[1]).unwrap();
    assert!(
        !comments1.iter().any(|c| c.content.contains("已降级无职能")),
        "合法子单不应有降级评论: {comments1:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// file: 锚点拓扑约束回归锁（根修）。谓词矩阵在
// nemesis-board anchor/tests.rs；此处钉三个决策面的行为：重平衡不偷拓扑受
// 限单 / 重派失败补偿评论 / 匹配器与兜底对 file: 锚点单返回空候选。
// ===========================================================================

/// 重平衡偷单过滤：超载源两条排队单，file: 锚点的必须原地保留（转派远端
/// 必被拓扑闸拒绝且 cancel 先行不可逆），无锚点的照常搬走——过滤必须是
/// 选择性的，不是一刀切。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_rebalance_skips_file_anchor_queued_but_moves_plain() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-rb-file");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let actor = Actor::admin("w5");
    let cluster = offline_cluster(&dir, "w5-rbf-c");
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-tgt", &[], &[]);
    // cap=1：B1.4 后由 backend 问询（测试环境无 live config → 兜底 1）。

    let mk = |t: &str, ac: Option<&str>| {
        store
            .create_issue(nemesis_board::NewIssue {
                title: t.into(),
                acceptance_criteria: ac.map(str::to_string),
                ..Default::default()
            })
            .unwrap()
    };
    // 甲：file: 锚点（拓扑受限）；乙：无锚点（可转派）。同挂超载源。
    let file_anchored = mk(
        "拓扑受限甲",
        Some("[CHECK] file:deliverables/plan.md exists"),
    );
    let plain = mk("普通乙", None);
    // 双档拍板：乙钉集群档——重平衡重派走 dispatch_issue_core（显式非
    // 本地词目标），默认本地档会在档位预检被 loud 拒。甲被 file: 锚点
    // 过滤原地保留（不进重派管线），无需钉档。
    store
        .set_issue_execution(plain.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    store
        .insert_dispatch("w5-rbf-x", file_anchored.id, "node-src", &actor)
        .unwrap();
    store
        .insert_dispatch("w5-rbf-y", plain.id, "node-src", &actor)
        .unwrap();

    let moved = super::rebalance_queued_to_worker(&store, &cluster, "node-tgt", &actor).await;
    assert_eq!(
        moved, 1,
        "file: 锚点单跳过、无锚点单搬走（free=1 只搬一单）"
    );

    // 甲：排队派发原地保留（仍活跃、未被 cancel、无补偿评论——它根本没
    // 进偷单流程）。
    assert!(
        store.has_active_dispatch(file_anchored.id).unwrap(),
        "file: 锚点排队单必须原地保留"
    );
    let kept = store.list_dispatches(file_anchored.id).unwrap();
    assert!(
        kept.iter().any(|d| d.task_id == "w5-rbf-x"),
        "原派发不得被取消: {kept:?}"
    );
    assert!(
        !store
            .list_comments(file_anchored.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("重平衡")),
        "拓扑跳过不是异常，不得落补偿评论"
    );

    // 乙：正常重平衡（新派发挂 node-tgt + ↳ 评论）。
    assert!(store.has_active_dispatch(plain.id).unwrap());
    assert!(
        store
            .list_comments(plain.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("转派至 node-tgt")),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 重派失败补偿（事故面的最小重演）：排队单被 cancel 后重派因
/// 状态闸失败（issue 已 Blocked）→ moved=0 + ⛔ 系统评论诚实留痕 + issue
/// 无活跃派发——「无声死透」必须变成「可见停车」。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn w5_rebalance_failure_leaves_compensation_comment() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-rb-comp");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let actor = Actor::admin("w5");
    let cluster = offline_cluster(&dir, "w5-rbc-c");
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-tgt", &[], &[]);
    // cap=1：B1.4 后由 backend 问询（测试环境无 live config → 兜底 1）。

    // 垫行：file: 锚点排队单把 node-src 推成超载（load 2 > cap 1）且自身
    // 被拓扑过滤跳过（不消耗 free）——补偿测试只需关注 Blocked 单。
    let shim = store
        .create_issue(nemesis_board::NewIssue {
            title: "垫行（拓扑受限）".into(),
            acceptance_criteria: Some("[CHECK] file:deliverables/plan.md exists".into()),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("w5-rbc-shim", shim.id, "node-src", &actor)
        .unwrap();

    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "补偿面".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("w5-rbc-x", issue.id, "node-src", &actor)
        .unwrap();
    // Backlog → Blocked 合法转移：制造「排队单在、issue 不可派」的组合
    // （真机形态：cancel 落库后重派被状态闸拒绝）。
    store
        .transition_issue(issue.id, IssueStatus::Blocked, &actor)
        .unwrap();

    let moved = super::rebalance_queued_to_worker(&store, &cluster, "node-tgt", &actor).await;
    assert_eq!(moved, 0, "重派失败不得计入 moved");

    // 原排队派发已被 cancel（不可逆），issue 无活跃派发。
    let dispatches = store.list_dispatches(issue.id).unwrap();
    assert!(
        dispatches.iter().all(|d| d.task_id != "w5-rbc-x"
            || d.state == nemesis_board::models::dispatch_state::CANCELLED),
        "原排队派发必须已终态: {dispatches:?}"
    );
    assert!(!store.has_active_dispatch(issue.id).unwrap());

    // 补偿评论：失败原因 + 现状 + 可重派指引。
    let comments = store.list_comments(issue.id).unwrap();
    let comp = comments
        .iter()
        .find(|c| c.content.contains("D0b 重平衡转派失败"))
        .expect("必须有 ⛔ 补偿评论");
    assert!(
        comp.content.contains("node-src"),
        "评论须带原 worker: {comp:?}"
    );
    assert!(
        comp.content.contains("已被取消且无法自动恢复"),
        "评论须诚实说明不可逆: {comp:?}"
    );
    // 垫行：拓扑跳过、原地保留、无补偿评论。
    assert!(store.has_active_dispatch(shim.id).unwrap());
    assert!(
        !store
            .list_comments(shim.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("重平衡"))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 匹配器与兜底两个决策面对 file: 锚点单必须返回空（远端候选注定被拓扑
/// 闸拒绝，不得产出非法目标）；无锚点对照臂照常产出候选。
#[cfg(feature = "cluster")]
#[test]
fn w5_rank_and_fallback_return_empty_for_file_anchor_issue() {
    let dir = unique_dir("w5-rank-file");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let cluster = offline_cluster(&dir, "w5-rf-c");
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-qa", &["qa"], &[]);

    let file_anchored = bare_issue(Some("qa"), &[]);
    let mut anchored = file_anchored.clone();
    anchored.acceptance_criteria = Some("[CHECK] file:deliverables/spec.md exists".to_string());

    // rank：file: 锚点 → 空候选（即使匹配节点在线）。④-g：web 适配器
    // 退役，改走 matcher_candidates + core 直通（同一候选池构造）。
    let candidates = super::dispatch::matcher_candidates(&store, &cluster);
    assert!(
        nemesis_workflow_core::selector::rank_dispatch_candidates(&store, &candidates, &anchored)
            .is_empty(),
        "file: 锚点单必须返回空候选"
    );
    // 对照：同单去掉锚点 → 候选恢复（过滤是锚点驱动的，不是别的什么）。
    assert_eq!(
        nemesis_workflow_core::selector::rank_dispatch_candidates(
            &store,
            &candidates,
            &file_anchored
        ),
        vec!["node-qa".to_string()]
    );

    // pick_fallback_target：file: 锚点 → None（兜底产物全是远端节点）。
    // ④-g：web 适配器退役，改走 matcher_candidates + core 直通（同一候选
    // 池构造，语义等价）。
    let cfg = nemesis_config::BoardFlagConfig::default();
    assert!(
        nemesis_workflow_core::selector::pick_fallback_target(
            Some(&cfg),
            &store,
            &candidates,
            &anchored
        )
        .is_none()
    );
    // 对照：无锚点单兜底照常（在线节点存在 → Some）。
    assert!(
        nemesis_workflow_core::selector::pick_fallback_target(
            Some(&cfg),
            &store,
            &candidates,
            &file_anchored
        )
        .is_some()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// （机制加固， clobber 根修）：rebase_board_onto_disk——
// 磁盘为底只嫁接 board 段；窗口期外部写者的非 board 改动不得被回滚。
#[test]
fn test_rebase_board_onto_disk_preserves_external_writes() {
    let dir = unique_dir("config-rebase");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    // 磁盘 v1：外部写者写入的 model_list（m1）。
    std::fs::write(
        &path,
        r#"{"model_list":[{"model_name":"m1","model":"prov/m1","api_key":"sk-1"}]}"#,
    )
    .unwrap();
    // 陈旧快照（live cache 形态）：快照里还是 m1。
    let stale: nemesis_config::Config =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    // 窗口期：外部写者把磁盘改到 v2（m1 → m2，模拟 CLI model add 换键）。
    std::fs::write(
        &path,
        r#"{"model_list":[{"model_name":"m2","model":"prov/m2","api_key":"sk-2"}]}"#,
    )
    .unwrap();
    // 本次 board.config.set 的产物 = 陈旧快照 + 新 board 值。
    let mut mutated = stale.clone();
    let board = mutated.board.get_or_insert_with(Default::default);
    board.unlimited_mode = true;

    let merged = super::rebase_board_onto_disk(mutated, &path).unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&serde_json::to_string(&merged).unwrap()).unwrap();
    assert_eq!(
        raw["model_list"][0]["model_name"], "m2",
        "窗口期外部写者的非 board 改动不得被整份回写回滚（P5 clobber 根修）"
    );
    assert_eq!(
        raw["board"]["unlimited_mode"], true,
        "本次 board 段新值必须保留"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// exec 锚点开关/超时进 config.set 白名单；get 序列化
// typed board 段自动透出。
#[tokio::test]
async fn test_board_config_set_exec_anchor_keys() {
    let dir = unique_dir("config-exec-anchor");
    let ctx = make_ctx_with_board(&dir);

    let out = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.exec_anchors_enabled", "value": true }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);
    let out = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.exec_anchor_timeout_secs", "value": 60 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);

    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["review"]["exec_anchors_enabled"], true);
    assert_eq!(out["review"]["exec_anchor_timeout_secs"], 60);

    // 盘上真实落盘（rebase 后 board 段照常落）。
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["review"]["exec_anchors_enabled"], true);
    assert_eq!(raw["board"]["review"]["exec_anchor_timeout_secs"], 60);

    // 超时键非负整数闸。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.exec_anchor_timeout_secs", "value": "soon" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("非负整数"), "实际报错：{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

// 必检计划闸（SKIP≠PASS）：config.set 白名单 round-trip
// （typed 序列化自动透出 + 盘上落盘 + 布尔闸）。
#[tokio::test]
async fn test_board_config_set_require_check_plan_roundtrip() {
    let dir = unique_dir("config-check-plan");
    let ctx = make_ctx_with_board(&dir);

    let out = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.require_check_plan", "value": true }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["updated"], true);

    let out = dispatch(&ctx, "config.get", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["review"]["require_check_plan"], true);

    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(raw["board"]["review"]["require_check_plan"], true);

    // 非布尔 loud 拒绝。
    let err = dispatch(
        &ctx,
        "config.set",
        serde_json::json!({ "key": "review.require_check_plan", "value": "yes" }),
    )
    .await
    .unwrap_err();
    assert!(!err.is_empty(), "字符串值必须被布尔闸拒绝");

    let _ = std::fs::remove_dir_all(&dir);
}

// 观测面：plan 预览查询（plan.list/plan.get）
#[cfg(feature = "cluster")]
#[tokio::test]
async fn plan_query_list_and_get_full_fields() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-query-full");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "P11 观测父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    let mut subs = vec![sub("子单甲", vec![]), sub("子单乙", vec![0])];
    subs[0].required_role = "developer".to_string();
    subs[1].required_profession = "dev:cpp".to_string();
    super::PLAN_CACHE.lock().remove("pl-a3-full"); // 防御性清场（static 进程级共享）
    super::PLAN_CACHE.lock().insert(
        "pl-a3-full".to_string(),
        super::PlanPreview {
            issue_id: issue.id,
            subs: subs.clone(),
            downgrades: vec![(1, "dev:cpp:坏的".to_string())],
            scope_expansions: Vec::new(),
            created_at: Instant::now(),
        },
    );

    // list（按 issue 过滤）全字段投影。
    let out = dispatch(
        &ctx,
        "plan.list",
        serde_json::json!({ "issue_id": issue.id }),
    )
    .await
    .unwrap()
    .unwrap();
    let mine: Vec<_> = out["plans"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["plan_id"] == "pl-a3-full")
        .collect();
    assert_eq!(mine.len(), 1, "该 issue 恰一条: {out}");
    let p = mine[0];
    assert_eq!(p["issue_id"], issue.id);
    assert_eq!(p["issue_number"], issue.number, "issue_number 应附属投影");
    assert_eq!(p["sub_count"], 2);
    assert_eq!(p["subs"][0]["title"], "子单甲");
    assert_eq!(p["subs"][0]["required_role"], "developer");
    assert_eq!(p["subs"][1]["required_profession"], "dev:cpp");
    assert_eq!(p["subs"][1]["depends_on"], serde_json::json!([0]));
    assert_eq!(
        p["downgrades"],
        serde_json::json!([[1, "dev:cpp:坏的"]]),
        "降级明细应随预览带出"
    );
    let ttl = p["ttl_remaining_secs"].as_u64().unwrap();
    assert!(ttl > 590 && ttl <= 600, "ttl 应贴近 600 上限: {ttl}");
    assert!(
        p["created_ms"].as_u64().unwrap() < 5_000,
        "刚种入的条目 elapsed 应极小"
    );

    // get 单查同投影。
    let out = dispatch(
        &ctx,
        "plan.get",
        serde_json::json!({ "plan_id": "pl-a3-full" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["plan_id"], "pl-a3-full");
    assert_eq!(out["sub_count"], 2);
    assert_eq!(out["ttl_remaining_secs"], p["ttl_remaining_secs"]);

    // list 无过滤含本条；别的 issue 过滤不串台。
    let out = dispatch(&ctx, "plan.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert!(
        out["plans"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["plan_id"] == "pl-a3-full")
    );
    let out = dispatch(
        &ctx,
        "plan.list",
        serde_json::json!({ "issue_id": issue.id + 999 }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        !out["plans"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["plan_id"] == "pl-a3-full")
    );

    super::PLAN_CACHE.lock().remove("pl-a3-full");
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn plan_query_missing_and_expired_states() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-query-states");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "P11 状态父单".to_string(),
            ..Default::default()
        })
        .unwrap();

    // ① 不存在 → 诚实报错（不静默空对象）。
    let err = dispatch(
        &ctx,
        "plan.get",
        serde_json::json!({ "plan_id": "pl-a3-nope" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("不存在、已过期或已消费"), "{err}");

    // ② 过期 → 报错 + 缓存条目顺带摘除；list 只留存活（TTL 惰性过滤）。
    // 回拨 created_at 需 Instant 纪元余量；刚启动系统回拨不了 → 环境边界
    // 诚实跳过（探针纪律：依赖外部环境的前提不满足不硬跑）。
    let Some(stale) = Instant::now().checked_sub(std::time::Duration::from_secs(700)) else {
        eprintln!("SKIP 过期态断言：系统刚启动，Instant 纪元余量不足 700s");
        return;
    };
    super::PLAN_CACHE.lock().insert(
        "pl-a3-stale".to_string(),
        super::PlanPreview {
            issue_id: issue.id,
            subs: vec![sub("过期子单", vec![])],
            downgrades: Vec::new(),
            scope_expansions: Vec::new(),
            created_at: stale,
        },
    );
    seed_plan("pl-a3-fresh", issue.id, vec![sub("新鲜子单", vec![])]);
    let err = dispatch(
        &ctx,
        "plan.get",
        serde_json::json!({ "plan_id": "pl-a3-stale" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("过期"), "应指明过期: {err}");
    assert!(
        super::PLAN_CACHE.lock().get("pl-a3-stale").is_none(),
        "过期条目应被 get 顺带摘除"
    );

    let out = dispatch(
        &ctx,
        "plan.list",
        serde_json::json!({ "issue_id": issue.id }),
    )
    .await
    .unwrap()
    .unwrap();
    let ids: Vec<&str> = out["plans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["plan_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"pl-a3-fresh"), "存活条目应返回: {ids:?}");
    assert!(!ids.contains(&"pl-a3-stale"), "过期条目应被过滤: {ids:?}");
    assert!(
        super::PLAN_CACHE.lock().get("pl-a3-fresh").is_some(),
        "list 不得误删存活条目"
    );

    super::PLAN_CACHE.lock().remove("pl-a3-fresh");
    let _ = std::fs::remove_dir_all(&dir);
}
/// 完成才写入，查询「正在跑」返回空，编排者无法区分拆解中与没跑。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn plan_list_includes_running_entries() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("plan-list-running");
    let ctx = make_ctx_with_board(&dir);
    // 65s 回拨需 Instant 纪元余量（elapsed_secs>=64 断言依赖真实历史时刻）；
    // 刚启动系统回拨不了 → 环境边界诚实跳过（同下方过期态断言纪律）。
    let Some(started) = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(65))
    else {
        eprintln!("SKIP running 投影断言：系统刚启动，Instant 纪元余量不足 65s");
        return;
    };
    super::RUNNING_PLANS.lock().insert(
        "pl-running-1".to_string(),
        super::RunningPlan {
            issue_id: 42,
            started_at: started,
            attempt: 1,
            phase: "planning",
        },
    );
    let out = dispatch(&ctx, "plan.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let plans = out["plans"].as_array().unwrap();
    // 按 plan_id 收敛断言（并行测试的在途链条目也在全局注册表里——跨 store
    // issue_id 撞号会混进列表，只断言自家条目在场且形态正确）。
    let mine: Vec<_> = plans
        .iter()
        .filter(|p| p["plan_id"] == "pl-running-1")
        .collect();
    assert_eq!(mine.len(), 1, "running 条目应出现在列表: {plans:?}");
    assert_eq!(mine[0]["status"], "running");
    assert_eq!(mine[0]["issue_id"], 42);
    assert!(
        mine[0]["elapsed_secs"].as_u64().unwrap() >= 64,
        "应带已等待秒数: {:?}",
        mine[0]
    );
    // issue_id 过滤同样命中。
    let out = dispatch(&ctx, "plan.list", serde_json::json!({ "issue_id": 42 }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["plans"].as_array().unwrap().len(), 1);
    let out = dispatch(&ctx, "plan.list", serde_json::json!({ "issue_id": 43 }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["plans"].as_array().unwrap().len(), 0);
    // plan.get 对 running 条目返回 running 投影（不再是「不存在」歧义）。
    let out = dispatch(
        &ctx,
        "plan.get",
        serde_json::json!({ "plan_id": "pl-running-1" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["status"], "running");
    assert_eq!(out["issue_id"], 42);
    super::RUNNING_PLANS.lock().remove("pl-running-1");
    let _ = std::fs::remove_dir_all(&dir);
}

/// project.create 同名友好错误回归（用户实测）：项目名 UNIQUE
/// 约束此前透传裸 `UNIQUE constraint failed: project.name`——用户看不懂。
/// 预检后应为中文提示（含项目名 + 处理指引）。
#[tokio::test]
async fn project_create_duplicate_name_friendly_error() {
    let dir = unique_dir("project-dup-name");
    let ctx = make_ctx_with_board(&dir);
    let first = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "重名探针项目" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(first["created"], true, "{first}");
    let err = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "重名探针项目" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("已存在同名项目"), "{err}");
    assert!(err.contains("重名探针项目"), "错误应带项目名: {err}");
    assert!(
        err.contains("唯一"),
        "错误应说明原因（项目名需唯一）: {err}"
    );
    // 归档后的同名项目同样占名（UNIQUE 不看 status），提示保持一致。
    let pid = first["project"]["id"].as_i64().unwrap();
    dispatch(
        &ctx,
        "project.update",
        serde_json::json!({ "id": pid, "status": "archived" }),
    )
    .await
    .unwrap()
    .unwrap();
    let err = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "重名探针项目" }),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("已存在同名项目"),
        "归档同名也应被预检拦截: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-A 批 4（2026-12-17 首单四缺陷）后端双保险：requirement_doc >4MB
/// 直接拒绝（拦「绕过前端的直接调用」；WS 4MB 消息上限是实际传输瓶颈，
/// 正常前端 3.5MB 预校验拦在更前面）。拒绝零副作用：脚手架/库行都不产生，
/// 同名项目随后可正常创建。
#[tokio::test]
async fn project_create_requirement_doc_over_cap_rejected_without_side_effects() {
    let dir = unique_dir("project-reqdoc-cap");
    let ctx = make_ctx_with_board(&dir);
    // 超限一个字节的边界形态（4MB 恰好不超、4MB+1 拒绝）。
    let big = "a".repeat(4 * 1024 * 1024 + 1);
    let err = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "超大需求项目", "requirement_doc": big }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("需求文档过大"), "{err}");
    assert!(err.contains("上限 4 MB"), "{err}");
    // 零副作用：没有留下库行/脚手架——同名可再建。
    let ok = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "超大需求项目" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(ok["created"], true, "{ok}");
    let _ = std::fs::remove_dir_all(&dir);
}

// 拆解超时重拆链 / superseded 双闸 / 重启恢复（计划 Part 1）

/// 本批 Part 1 测试串行闸：RUNNING_PLANS 是进程级全局，而各测试的独立
/// BoardStore 里 issue id 都从 1 起——并行跑会跨 store 误匹配 issue_id
///（让恢复扫描误判「在途链」/ issue.list 投影串台）。background_registry
/// TEST_LOCK 同款纪律。
///
/// BUG-② 派发闸后**读侧也入册**：`dispatch_issue_core` 会
/// 读 PLAN_CACHE/RUNNING_PLANS 拦「挂有未确认计划的父单」——所有走到
/// 派发路径的测试（含只读负例）必须持本锁，否则其他测试的残留条目按
/// issue id 撞库误拦（9 个派发测试并行假红）。`pub(super)`：touchpoint_tests
/// 的规格闸链测试消费同一组全局，同锁串行。
pub(super) static PLAN_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 派发闸读的两个进程级全局的开场清残留（B2.2 起两族恒编译——board-only
/// 形态缓存恒空，清场幂等零波及）。持 PLAN_TEST_LOCK 期间调用——plan 链
/// 测试按设计会留条目（superseded mock 中途摘除后不回填等），不清则后续
/// 派发测试按 issue id 撞库确定性误拦（首个派发测试假红）。
pub(super) fn clear_plan_globals() {
    super::PLAN_CACHE.lock().clear();
    super::RUNNING_PLANS.lock().clear();
}
/// issue.list planning 投影（A）：命中 RUNNING_PLANS 的单带
/// planning{elapsed_secs, attempt}（重拆后 attempt 正确）；未命中单无该键。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn issue_list_includes_planning_projection() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("issue-list-planning");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let a = store
        .create_issue(nemesis_board::NewIssue {
            title: "拆解中甲".to_string(),
            ..Default::default()
        })
        .unwrap();
    let b = store
        .create_issue(nemesis_board::NewIssue {
            title: "旁观的乙".to_string(),
            ..Default::default()
        })
        .unwrap();
    // 65s 回拨需 Instant 纪元余量（elapsed_secs>=64 断言依赖真实历史时刻）；
    // 刚启动系统回拨不了 → 环境边界诚实跳过（同过期态断言纪律）。
    let Some(started) = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(65))
    else {
        eprintln!("SKIP planning 投影断言：系统刚启动，Instant 纪元余量不足 65s");
        return;
    };
    super::RUNNING_PLANS.lock().insert(
        "pl-proj-1".to_string(),
        super::RunningPlan {
            issue_id: a.id,
            started_at: started,
            attempt: 2,
            phase: "planning",
        },
    );
    let out = dispatch(&ctx, "issue.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let rows = out["issues"].as_array().unwrap();
    let ra = rows.iter().find(|r| r["id"] == a.id).unwrap();
    let rb = rows.iter().find(|r| r["id"] == b.id).unwrap();
    assert!(ra["planning"].is_object(), "命中单应带 planning 投影: {ra}");
    assert_eq!(ra["planning"]["attempt"], 2, "重拆后 attempt 应正确");
    assert!(
        ra["planning"]["elapsed_secs"].as_u64().unwrap() >= 64,
        "elapsed 应为已等待秒数: {ra}"
    );
    assert!(
        rb.get("planning").is_none(),
        "未命中单不得带 planning 键: {rb}"
    );
    super::RUNNING_PLANS.lock().remove("pl-proj-1");
    let _ = std::fs::remove_dir_all(&dir);
}
// U-C：issue.timeline 表面契约 ---

#[tokio::test]
async fn test_issue_timeline_surface_contract() {
    let dir = unique_dir("timeline");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();

    let id = store
        .create_issue(NewIssue {
            title: "时间线单".into(),
            creator: Actor::admin("tester"),
            ..NewIssue::default()
        })
        .unwrap()
        .id;
    store
        .add_activity(
            id,
            &Actor::admin("tester"),
            "auto_decide",
            Some(r#"{"verdict":"PASS"}"#),
        )
        .unwrap();
    store
        .add_comment(NewComment {
            issue_id: id,
            author: Actor::admin("tester"),
            content: "交付首行\n全文第二行".into(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();
    store
        .insert_dispatch("task-tl", id, "node-w", &Actor::admin("tester"))
        .unwrap();

    // by id：事件按时间升序，源齐备；无 cluster 装配 → 无 cluster_task/continuation。
    let out = dispatch(&ctx, "issue.timeline", serde_json::json!({ "id": id }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issue"], "NB-1");
    let events = out["events"].as_array().expect("events array");
    let sources: Vec<&str> = events
        .iter()
        .map(|e| e["source"].as_str().unwrap())
        .collect();
    assert!(sources.contains(&"activity"), "sources: {sources:?}");
    assert!(sources.contains(&"comment") && sources.contains(&"dispatch"));
    assert!(!sources.contains(&"cluster_task") && !sources.contains(&"continuation"));
    // 时间升序（同刻 tie-break 也不允许倒序）。
    let tss: Vec<i64> = events.iter().map(|e| e["ts"].as_i64().unwrap()).collect();
    let mut sorted = tss.clone();
    sorted.sort_unstable();
    assert_eq!(tss, sorted, "events not time-ascending: {tss:?}");
    // 评论摘要 = 首行。
    let comment = events.iter().find(|e| e["source"] == "comment").unwrap();
    assert_eq!(comment["summary"], "交付首行");

    // by number 兼容。
    let out = dispatch(
        &ctx,
        "issue.timeline",
        serde_json::json!({ "number": "NB-1" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issue_id"], id);

    // 缺参 → 诚实报错；单子不存在 → 诚实报错。
    assert!(
        dispatch(&ctx, "issue.timeline", serde_json::json!({}))
            .await
            .is_err()
    );
    assert!(
        dispatch(
            &ctx,
            "issue.timeline",
            serde_json::json!({ "number": "NB-999" })
        )
        .await
        .is_err()
    );
    // commands() 清单含 issue.timeline（注册表漂移闸）。
    assert!(BoardHandler.commands().contains(&"issue.timeline"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// U-A（停车现场工程）：no_match 停车落现场档案。HANDOFF_
/// WORKSPACE 是模块级 OnceLock（BASELINE_PUSHER 同款单测不装配零波及）——
/// 本测试与 board.resume 归档回归钉竞争首装：PLAN_TEST_LOCK 严格串行下
/// 谁先谁定根，后者从槽位读回同根继续断言（路径派生自槽位，断言不变）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn ua_no_match_park_writes_handoff_archive() {
    // 派发路径读 PLAN_CACHE/RUNNING_PLANS 进程级全局（BUG-② 派发闸），
    // 与 seed_plan/plan 链测试按 issue id 撞库——串行持锁 + 开场清残留。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("ua-handoff-ws");
    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    let ws = if super::install_handoff_workspace(ws.clone()) {
        ws
    } else {
        // 后装：槽位已被（resume 归档钉）占用——复用同根（可能已被上一
        // 位测试删除，重建即可；内容互不依赖，路径一致就够）。
        let existing = super::handoff_workspace_root().expect("已装必有根").clone();
        std::fs::create_dir_all(&existing).ok();
        existing
    };

    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-ua");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "UA 父".into(),
            ..Default::default()
        })
        .unwrap();
    let a = planner_child(&store, parent.id, "UA 子A", vec!["no-such-tag".to_string()]);
    // 双档拍板：钉集群档——本地档自动波收 self 走本地面（⛔ 诚实失败，
    // 不落停车档案），no_match 档案链属集群臂。
    store
        .set_issue_execution(a.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    // 无匹配停车（⏸ 评论照常）+ 档案落盘。
    assert_eq!(
        super::dispatch_subissue_auto(&store, Some(&cluster), a.id, &actor, true).unwrap(),
        None
    );
    let path = nemesis_board::handoff::handoff_path(&ws, &a.number);
    assert!(path.is_file(), "停车档案必须落盘：{}", path.display());
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(doc["schema"], 1);
    assert_eq!(doc["stop_kind"], "no_match");
    assert_eq!(doc["suggested_action"], "retry");
    assert_eq!(
        doc["environment"]["required_tags"],
        serde_json::json!(["no-such-tag"])
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 送达失败自动重试 sweep 闸序（多角度审计-13）：预算熔断 →
// 退避 → 执行器。真派发腿（RPC 达成）归 cluster-uat；本节钉 surface 契约。

/// 造一个「送达失败池成员」：backlog + 失败派发行 + n 条 ⛔ 系统评论。
#[cfg(feature = "cluster")]
fn send_failure_issue(
    store: &Arc<BoardStore>,
    actor: &Actor,
    title: &str,
    markers: usize,
) -> nemesis_board::Issue {
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: title.to_string(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch(
            &format!("task-sf-{}", issue.id),
            issue.id,
            "node-gone",
            actor,
        )
        .unwrap();
    store
        .finish_dispatch(&format!("task-sf-{}", issue.id), "failed")
        .unwrap();
    for i in 0..markers {
        store
            .add_comment(nemesis_board::models::NewComment {
                issue_id: issue.id,
                author: actor.clone(),
                content: format!(
                    "{}：[送达] 第 {i} 次连接拒绝",
                    nemesis_board::SEND_FAILURE_MARK
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            })
            .unwrap();
    }
    issue
}

/// 预算熔断：attempts(2) > cap(1) → 🛑 转人工评论，落盘即出池。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn send_failure_budget_fuse_parks_issue_with_stop_comment() {
    let dir = unique_dir("sf-fuse");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let issue = send_failure_issue(&store, &actor, "超预算单", 2);
    let pool = || {
        store
            .list_send_failure_candidates(nemesis_board::SEND_FAILURE_MARK)
            .unwrap()
    };
    assert_eq!(pool().len(), 1, "前置：失败单在池");

    let cfg = nemesis_config::BoardFlagConfig {
        budget: nemesis_config::BoardBudgetConfig {
            max_send_retries: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let cluster = offline_cluster(&dir, "coord-sf-fuse");
    let (considered, dispatched, _failed) =
        super::sweep_parked_dispatches_with_config(Some(&cfg), &store, &cluster, &actor, false);
    assert_eq!(dispatched, 0, "熔断不得派发");
    assert_eq!(considered, 1, "池内唯一成员被审视");
    let comments = store.list_comments(issue.id).unwrap();
    let stop = comments
        .iter()
        .find(|c| c.content.contains("已达预算上限"))
        .expect("🛑 转人工评论必须落盘");
    assert!(
        stop.content.contains("max_send_retries=1"),
        "文案带配置键：{}",
        stop.content
    );
    assert!(
        pool().is_empty(),
        "🛑 落盘 = 最后一条 system 评论不再是 ⛔ → 出池"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// unlimited_mode=true → 熔断关闭（cap 视为 0）：不派发、不落评论、
/// 单子留在池里等退避。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn send_failure_fuse_disabled_by_unlimited_mode() {
    let dir = unique_dir("sf-nofuse");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let issue = send_failure_issue(&store, &actor, "不限模式单", 2);
    let cfg = nemesis_config::BoardFlagConfig {
        unlimited_mode: true,
        budget: nemesis_config::BoardBudgetConfig {
            max_send_retries: 3,
            ..Default::default()
        },
        ..Default::default()
    };
    let cluster = offline_cluster(&dir, "coord-sf-free");
    let (_, dispatched, _) =
        super::sweep_parked_dispatches_with_config(Some(&cfg), &store, &cluster, &actor, false);
    assert_eq!(dispatched, 0, "退避未到（fresh ⛔）不得派发");
    assert!(
        !store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("已达预算上限")),
        "unlimited_mode 下熔断必须关闭"
    );
    assert_eq!(
        store
            .list_send_failure_candidates(nemesis_board::SEND_FAILURE_MARK)
            .unwrap()
            .len(),
        1,
        "仍在池等退避"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 退避闸：末次失败 = 刚刚（attempts=1 → 60s 窗口），sweep 本 tick 必须跳过
/// 零派发、零副作用、留池。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn send_failure_backoff_gate_skips_fresh_failure() {
    let dir = unique_dir("sf-backoff");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let issue = send_failure_issue(&store, &actor, "退避中单", 1);
    let cluster = offline_cluster(&dir, "coord-sf-bo");
    let (considered, dispatched, failed) =
        super::sweep_parked_dispatches_with_config(None, &store, &cluster, &actor, false);
    assert_eq!(considered, 1);
    assert_eq!(dispatched, 0, "退避窗口内不得派发");
    assert_eq!(failed, 0);
    assert_eq!(
        store.list_comments(issue.id).unwrap().len(),
        1,
        "退避跳过零副作用（只有那条 ⛔）"
    );
    assert_eq!(
        store
            .list_send_failure_candidates(nemesis_board::SEND_FAILURE_MARK)
            .unwrap()
            .len(),
        1,
        "留池"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// recover_review_feedback：只认「❌ agent 验收未通过」**开头**的 Comment；
/// 人工评论引用「## 差距」字样（contains 曾误捞）不得误当自动重派差距。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn recover_review_feedback_anchored_prefix_not_contains() {
    let dir = unique_dir("sf-feedback");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "反馈找回".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        nemesis_workflow_core::dispatch::recover_review_feedback(&store, issue.id),
        None,
        "无评论不造空意见"
    );

    let user_comment = |content: &str| {
        store
            .add_comment(nemesis_board::models::NewComment {
                issue_id: issue.id,
                author: actor.clone(),
                content: content.to_string(),
                parent_id: None,
                ctype: nemesis_board::CommentType::Comment,
            })
            .unwrap();
    };
    // 人工评审引用「## 差距」字样（非 ❌ 开头）——contains 语义会误捞。
    user_comment("worker 自述里写了 ## 差距 这几个字，但我这条是人工意见");
    assert_eq!(
        nemesis_workflow_core::dispatch::recover_review_feedback(&store, issue.id),
        None,
        "引用字样的人工评论不得误捞"
    );
    // 自动重派差距评论（❌ 开头）——唯一合法来源。
    user_comment("❌ agent 验收未通过（第 1/2 次重派）## 差距\n- 缺测试");
    let fb = nemesis_workflow_core::dispatch::recover_review_feedback(&store, issue.id)
        .expect("❌ 开头必须捞起");
    assert!(fb.starts_with("❌ agent 验收未通过"), "整段原文：{fb}");
    assert!(fb.contains("缺测试"));
    // 更新的一条覆盖旧条（取最后）。
    user_comment("❌ agent 验收未通过（第 2/2 次重派）## 差距\n- 仍缺测试");
    assert!(
        nemesis_workflow_core::dispatch::recover_review_feedback(&store, issue.id)
            .unwrap()
            .contains("仍缺测试"),
        "取最后一条 ❌ 开头评论"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// pick_send_failure_redispatch_target 三臂：末次 worker 在线 → 原地；
/// 末次 worker 消失 → 在线候选榜首；无派发记录 → None。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn pick_send_failure_target_prefers_last_worker_then_best_online() {
    let dir = unique_dir("sf-target");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("test-session");
    let cluster = offline_cluster(&dir, "coord-sf-t");
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: "node-py".into(),
        name: "PyWorker".into(),
        address: "127.0.0.1:19999".into(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".into(),
        capabilities: vec![],
        tags: vec!["python".into()],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    // ③-d 核心化：web 包装已撤（消费面仅测试），直接以候选池投影调 core。
    let candidates = matcher_candidates(&store, &cluster);

    // 无派发记录的单：在线候选存在时会走 rank 榜首臂；None 臂在下方
    // 空注册表 cluster 上断言（全员离线 = 调用方留池的语义面）。
    // 双档拍板：三张夹具单钉集群档——本地档的送达失败重派目标恒在
    // 本档内（"self" 兜底，不进集群阶梯），rank 榜首/None 语义属集群档。
    let bare = store
        .create_issue(nemesis_board::NewIssue {
            title: "无派发".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(bare.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();

    // 末次 worker 在线 → 原地重试。
    let online = store
        .create_issue(nemesis_board::NewIssue {
            title: "末次在线".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(online.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    store
        .insert_dispatch("task-t1", online.id, "node-py", &actor)
        .unwrap();
    assert_eq!(
        nemesis_workflow_core::dispatch::pick_send_failure_redispatch_target(
            &store,
            &candidates,
            online.id
        )
        .as_deref(),
        Some("node-py"),
        "末次 worker 在线 = 原地重试"
    );

    // 末次 worker 消失（从未注册）→ 在线候选榜首（node-py 唯一在线）。
    let gone = store
        .create_issue(nemesis_board::NewIssue {
            title: "末次消失".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(gone.id, Some(ExecutionTier::Cluster), &actor)
        .unwrap();
    store
        .insert_dispatch("task-t2", gone.id, "node-vanished", &actor)
        .unwrap();
    assert_eq!(
        nemesis_workflow_core::dispatch::pick_send_failure_redispatch_target(
            &store,
            &candidates,
            gone.id
        )
        .as_deref(),
        Some("node-py"),
        "末次 worker 消失 → 在线候选首选"
    );

    // 全员离线（换空注册表的 cluster）→ None。
    let empty_cluster = offline_cluster(&dir, "coord-sf-empty");
    empty_cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    let empty_candidates = matcher_candidates(&store, &empty_cluster);
    assert_eq!(
        nemesis_workflow_core::dispatch::pick_send_failure_redispatch_target(
            &store,
            &empty_candidates,
            bare.id
        ),
        None,
        "无派发记录 + 无在线节点 → None（调用方留池）"
    );
    assert_eq!(
        nemesis_workflow_core::dispatch::pick_send_failure_redispatch_target(
            &store,
            &empty_candidates,
            gone.id
        ),
        None,
        "末次 worker 消失 + 无在线节点 → None"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
// 依赖徽标投影：issue.list / issue.get 都带 depends_on
// [{id, number, status}]；status 变化后投影跟随（前端阻塞态判断数据源）。
#[tokio::test]
async fn test_issue_depends_on_projection() {
    let dir = unique_dir("depends-on-projection");
    let ctx = make_ctx_with_board(&dir);
    let store = ctx.state.board.as_ref().unwrap().store().clone();

    // 两个单：上游、 依赖 。
    let a = dispatch(&ctx, "issue.create", serde_json::json!({ "title": "上游" }))
        .await
        .unwrap()
        .unwrap()["issue"]["id"]
        .as_i64()
        .unwrap();
    let b = dispatch(&ctx, "issue.create", serde_json::json!({ "title": "下游" }))
        .await
        .unwrap()
        .unwrap()["issue"]["id"]
        .as_i64()
        .unwrap();
    store.set_issue_dependencies(b, &[a]).unwrap();

    // list：下游行带 depends_on，上游行空数组（加法投影，无依赖也输出键）。
    let out = dispatch(&ctx, "issue.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let rows = out["issues"].as_array().unwrap();
    let down = rows.iter().find(|r| r["id"] == b).unwrap();
    let ups = down["depends_on"].as_array().unwrap();
    assert_eq!(ups.len(), 1);
    assert_eq!(ups[0]["id"], a);
    assert_eq!(ups[0]["number"], "NB-1");
    assert_eq!(ups[0]["status"], "backlog");
    let up = rows.iter().find(|r| r["id"] == a).unwrap();
    assert!(up["depends_on"].as_array().unwrap().is_empty());

    // get：同投影存在。
    let out = dispatch(&ctx, "issue.get", serde_json::json!({ "id": b }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issue"]["depends_on"][0]["number"], "NB-1");

    // 上游 done 后投影跟随（前端据此解除阻塞徽标）。
    store
        .transition_issue(
            a,
            nemesis_board::models::IssueStatus::Done,
            &nemesis_board::Actor::system("board"),
        )
        .unwrap();
    let out = dispatch(&ctx, "issue.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let rows = out["issues"].as_array().unwrap();
    let down = rows.iter().find(|r| r["id"] == b).unwrap();
    assert_eq!(down["depends_on"][0]["status"], "done");

    let _ = std::fs::remove_dir_all(&dir);
}
// 决策可见性投影（批）：needs_user（停车强信号）/ attention
// （停滞弱信号）/ plan_ready（计划待发车中信号）三投影 + issue.decision
// 面板数据源。HANDOFF_WORKSPACE 是进程级 OnceLock（ua 测试唯一装配）——
// 全局侧走 scan_live_handoffs_in 纯内核，装配路径由 dispatch 级「无信号
// 形态」钉住（未装配 = 空档案集，诚实降级）。

fn handoff_map_entry(number: &str, stop_kind: &str) -> serde_json::Value {
    serde_json::json!({
        "schema": 1,
        "issue": number,
        "issue_id": 42,
        "stop_kind": stop_kind,
        "suggested_action": "manual_check",
        "hint": "先修 worker 环境再复评",
        "stopped_at": "2026-10-15T07:38:00Z",
    })
}

/// 状态闸：活档案只对 in_review / in_progress 亮牌——done/cancelled/backlog
/// 即使有漏归档旧档案也不得点亮（正确性兜底，归档只是时效优化）。
#[test]
fn needs_user_projection_gates_by_status() {
    let mut handoffs = std::collections::HashMap::new();
    handoffs.insert(
        "NB-5".to_string(),
        handoff_map_entry("NB-5", "unsure_streak"),
    );

    // 底座单走 store 构造（Issue 无 Default）；测试只消费 status/number，
    // 其余字段直接在 owned 副本上变异。
    let dir = unique_dir("needs-user-gate");
    let store = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let base = store
        .create_issue(nemesis_board::NewIssue {
            title: "闸门测试".into(),
            ..Default::default()
        })
        .unwrap();
    let mk = |status| nemesis_board::Issue {
        status,
        number: "NB-5".to_string(),
        ..base.clone()
    };

    // 闸内两态：亮牌 + 字段形态（stop_kind_label 映射、hint/stopped_at 透传）。
    let nu = super::needs_user_projection(&handoffs, &mk(IssueStatus::InReview), None).unwrap();
    assert_eq!(nu["stop_kind"], "unsure_streak");
    assert_eq!(nu["stop_kind_label"], "连续不确定");
    assert_eq!(nu["suggested_action"], "manual_check");
    assert_eq!(nu["hint"], "先修 worker 环境再复评");
    assert_eq!(nu["stopped_at"], "2026-10-15T07:38:00Z");
    assert!(super::needs_user_projection(&handoffs, &mk(IssueStatus::InProgress), None).is_some());

    // 闸外：有档案也不亮。
    for status in [
        IssueStatus::Backlog,
        IssueStatus::Todo,
        IssueStatus::Done,
        IssueStatus::Blocked,
        IssueStatus::Cancelled,
    ] {
        assert!(
            super::needs_user_projection(&handoffs, &mk(status), None).is_none(),
            "status={status:?} 不得亮牌"
        );
    }

    // 无档案：闸内也不亮。
    let empty: std::collections::HashMap<String, serde_json::Value> =
        std::collections::HashMap::new();
    assert!(super::needs_user_projection(&empty, &mk(IssueStatus::InReview), None).is_none());

    // 未知 stop_kind：标签兜底「停车待处理」，不炸投影。
    let mut odd = std::collections::HashMap::new();
    odd.insert("NB-5".to_string(), handoff_map_entry("NB-5", "future_kind"));
    let nu = super::needs_user_projection(&odd, &mk(IssueStatus::InReview), None).unwrap();
    assert_eq!(nu["stop_kind_label"], "停车待处理");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 触点臂（requirement-dev 等人裁决主形态）：pending 人工卡在场即亮牌，
/// 档案优先；done/cancelled 孤儿卡不亮。
#[test]
fn needs_user_projection_touchpoint_arm() {
    let dir = unique_dir("needs-user-tp");
    let store = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "触点亮牌测试".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &Actor::system("t"))
        .unwrap();
    let tp = store
        .create_touchpoint(&nemesis_board::models::NewTouchpoint {
            issue_id: issue.id,
            project_id: None,
            kind: nemesis_board::models::TouchpointKind::PlanConfirm,
            deadline_ms: 0,
            payload: "{}".into(),
        })
        .unwrap();
    let full = store.get_issue(issue.id).unwrap();
    let empty: std::collections::HashMap<String, serde_json::Value> =
        std::collections::HashMap::new();

    // 活卡在场：亮牌 + 触点定位字段（stop_kind=touchpoint + kind 中文标签
    // + open_workbench 指路 + id/kind 直达数据源）。
    let nu = super::needs_user_projection(&empty, &full, Some(&tp)).unwrap();
    assert_eq!(nu["stop_kind"], "touchpoint");
    assert_eq!(nu["stop_kind_label"], "方案待你确认");
    assert_eq!(nu["suggested_action"], "open_workbench");
    assert_eq!(nu["touchpoint_id"], tp.id);
    assert_eq!(nu["touchpoint_kind"], "plan_confirm");

    // 孤儿闸：done 承载单上的活卡不亮（裁决流外的异常残留）。
    store
        .transition_issue(issue.id, IssueStatus::InReview, &Actor::system("t"))
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::Done, &Actor::system("t"))
        .unwrap();
    let done = store.get_issue(issue.id).unwrap();
    assert!(super::needs_user_projection(&empty, &done, Some(&tp)).is_none());

    // 档案优先：in_review + 档案在场 + 活卡在场 → 档案臂胜出（不落触点形态）。
    let mut handoffs = std::collections::HashMap::new();
    let rev = store
        .create_issue(nemesis_board::NewIssue {
            title: "档案优先测试".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(rev.id, IssueStatus::InProgress, &Actor::system("t"))
        .unwrap();
    store
        .transition_issue(rev.id, IssueStatus::InReview, &Actor::system("t"))
        .unwrap();
    let rev_full = store.get_issue(rev.id).unwrap();
    handoffs.insert(
        rev_full.number.clone(),
        handoff_map_entry(&rev_full.number, "unsure_streak"),
    );
    let nu2 = super::needs_user_projection(&handoffs, &rev_full, Some(&tp)).unwrap();
    assert_eq!(nu2["stop_kind"], "unsure_streak");
    assert_eq!(nu2["stop_kind_label"], "连续不确定");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 可测内核扫描：合法档案进 map（按 issue 字段建键）；坏 JSON / 非 json
/// 后缀 / archive/ 子目录 / 缺 issue 字段 / 目录缺席 = 跳过（诚实无信号）。
#[test]
fn scan_live_handoffs_in_scans_valid_and_skips_dirty() {
    let dir = unique_dir("scan-handoffs");
    let handoffs = dir.join("board").join("handoffs");
    std::fs::create_dir_all(&handoffs).unwrap();
    std::fs::write(
        handoffs.join("NB-5.json"),
        serde_json::to_string(&handoff_map_entry("NB-5", "no_match")).unwrap(),
    )
    .unwrap();
    std::fs::write(
        handoffs.join("NB-6.json"),
        serde_json::to_string(&handoff_map_entry("NB-6", "budget")).unwrap(),
    )
    .unwrap();
    std::fs::write(handoffs.join("broken.json"), "{not json").unwrap();
    std::fs::write(handoffs.join("note.txt"), "x").unwrap();
    std::fs::create_dir_all(handoffs.join("archive")).unwrap();
    std::fs::write(
        handoffs.join("archive").join("NB-7.json"),
        serde_json::to_string(&handoff_map_entry("NB-7", "budget")).unwrap(),
    )
    .unwrap();
    std::fs::write(handoffs.join("NB-8.json"), r#"{"schema":1}"#).unwrap(); // 缺 issue 字段

    let map = super::scan_live_handoffs_in(&dir);
    assert_eq!(map.len(), 2, "只有 NB-5/NB-6 入册：{:?}", map.keys());
    assert_eq!(map["NB-5"]["stop_kind"], "no_match");
    assert_eq!(map["NB-6"]["stop_kind"], "budget");

    // 目录缺席 → 空 map（未装配/未停过车的常态路径）。
    let empty_dir = unique_dir("scan-handoffs-empty");
    assert!(super::scan_live_handoffs_in(&empty_dir).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&empty_dir);
}

/// 停滞弱信号：in_progress 且最后一条 system 评论命中 STALL_MARKER → true；
/// 普通 system 评论 / 非 in_progress / 无评论 = false。
#[cfg(feature = "cluster")]
#[test]
fn issue_needs_attention_gates_by_stall_marker_and_status() {
    let dir = unique_dir("attention");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("t");
    let mk = |title: &str| {
        store
            .create_issue(nemesis_board::NewIssue {
                title: title.to_string(),
                ..Default::default()
            })
            .unwrap()
    };

    let stalled = mk("停摆单");
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: stalled.id,
            author: actor.clone(),
            content: format!("{}：交付已收 900s 仍未合入。", nemesis_board::STALL_MARKER),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
    store
        .transition_issue(stalled.id, IssueStatus::InProgress, &actor)
        .unwrap();
    let stalled = store.get_issue(stalled.id).unwrap();
    assert!(super::issue_needs_attention(&store, &stalled));

    // 最新 system 评论无标记（停摆后被新一轮派发评论覆盖）→ 熄灭。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: stalled.id,
            author: actor.clone(),
            content: "正常系统评论".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
    let stalled = store.get_issue(stalled.id).unwrap();
    assert!(!super::issue_needs_attention(&store, &stalled));

    // 状态闸：in_review 带 STALL_MARKER 也不算（那是 needs_user 的领域）。
    let review = mk("送审单");
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: review.id,
            author: actor,
            content: format!("{}：x", nemesis_board::STALL_MARKER),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
    let mut review = store.get_issue(review.id).unwrap();
    review.status = IssueStatus::InReview;
    assert!(!super::issue_needs_attention(&store, &review));

    // 无评论：false。
    let quiet = mk("安静单");
    assert!(!super::issue_needs_attention(&store, &quiet));
    let _ = std::fs::remove_dir_all(&dir);
}

/// dispatch 级接线（无信号形态 + plan_ready 种入形态）：HANDOFF_WORKSPACE
/// 未装配 = needs_user 恒缺席（诚实降级，不炸列表）；plan_ready 走
/// PLAN_CACHE 全局——按 PLAN_TEST_LOCK 纪律串行 + 开场清残留。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn decision_visibility_projections_via_list_and_decision() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("decision-visibility");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let actor = Actor::admin("t");

    // 三单：parked(in_review 停车形态——无档案故 needs_user 不亮，钉诚实
    // 降级)、stalled(in_progress + 停摆哨兵)、plain(backlog 无事)。
    let parked = store
        .create_issue(nemesis_board::NewIssue {
            title: "停车单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(parked.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(parked.id, IssueStatus::InReview, &actor)
        .unwrap();

    let stalled = store
        .create_issue(nemesis_board::NewIssue {
            title: "停滞单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: stalled.id,
            author: actor.clone(),
            content: format!("{}：交付已收 900s 仍未合入。", nemesis_board::STALL_MARKER),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
    store
        .transition_issue(stalled.id, IssueStatus::InProgress, &actor)
        .unwrap();

    let plain = store
        .create_issue(nemesis_board::NewIssue {
            title: "安静单".into(),
            ..Default::default()
        })
        .unwrap();

    // issue.list：attention 只落在停滞单；needs_user 无档案恒缺席。
    let out = dispatch(&ctx, "issue.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let rows = out["issues"].as_array().unwrap().clone();
    let row = |num: &str| {
        rows.iter()
            .find(|r| r["number"] == num)
            .unwrap_or_else(|| panic!("row {num} missing"))
            .clone()
    };
    assert_eq!(row(&parked.number)["attention"], serde_json::Value::Null);
    assert_eq!(row(&stalled.number)["attention"], serde_json::json!(true));
    assert_eq!(row(&plain.number)["attention"], serde_json::Value::Null);
    assert_eq!(
        row(&parked.number)["needs_user"],
        serde_json::Value::Null,
        "未装配档案根 = 无信号，不得假亮"
    );
    assert_eq!(row(&parked.number)["plan_ready"], serde_json::Value::Null);

    // plan_ready 投影：缓存种入 → list 与 decision 同构带出。
    seed_plan("plan-dv-1", parked.id, vec![sub("子单", vec![])]);
    let out = dispatch(&ctx, "issue.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let rows = out["issues"].as_array().unwrap();
    let pr = rows.iter().find(|r| r["number"] == parked.number).unwrap()["plan_ready"].clone();
    assert_eq!(pr["plan_id"], "plan-dv-1");
    assert_eq!(pr["subs_count"], 1);
    assert!(pr["created_age_secs"].is_u64());

    // issue.decision：无参/未知单诚实报错。
    assert!(
        dispatch(&ctx, "issue.decision", serde_json::json!({}))
            .await
            .is_err()
    );
    assert!(
        dispatch(
            &ctx,
            "issue.decision",
            serde_json::json!({ "number": "NB-999" })
        )
        .await
        .is_err()
    );

    // decision 面板形态：needs_user/plan_ready/attention/handoff 全字段在
    // 场（online_nodes 无集群装配 = 空数组）；档案缺席 = handoff null。
    let out = dispatch(
        &ctx,
        "issue.decision",
        serde_json::json!({ "number": parked.number }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issue"], parked.number);
    assert_eq!(out["issue_id"], parked.id);
    assert_eq!(out["status"], "in_review");
    assert_eq!(out["needs_user"], serde_json::Value::Null);
    assert_eq!(out["handoff"], serde_json::Value::Null);
    assert_eq!(out["plan_ready"]["plan_id"], "plan-dv-1");
    assert_eq!(out["attention"], false);
    assert_eq!(out["online_nodes"], serde_json::json!([]));

    // 停滞单走 decision：attention true。
    let out = dispatch(
        &ctx,
        "issue.decision",
        serde_json::json!({ "id": stalled.id }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["status"], "in_progress");
    assert_eq!(out["attention"], true);
    assert_eq!(out["plan_ready"], serde_json::Value::Null);

    // commands() 清单含 issue.decision（注册表漂移闸）。
    assert!(BoardHandler.commands().contains(&"issue.decision"));

    // 清残留（plan 链纪律：持锁期间摘自己的条目）。
    super::PLAN_CACHE.lock().remove("plan-dv-1");
    let _ = std::fs::remove_dir_all(&dir);
}

// board.resume（停车续做正门，主会话污染根修） ---

#[test]
fn test_board_resume_prompt_contract() {
    let archive = r#"{"issue":"NB-9","reason":"UNSURE"}"#;
    let p = super::build_resume_prompt(
        "NB-9",
        "标题甲",
        "in_review",
        archive,
        Some("先复核锚点证据"),
    );
    assert!(p.contains("# 停车续做任务：NB-9"));
    assert!(p.contains("标题：标题甲"));
    assert!(p.contains("当前状态：in_review"));
    assert!(p.contains(archive), "档案 JSON 原文必须整体内联");
    assert!(p.contains("handoffs/NB-9.json"));
    assert!(p.contains("board_issue"), "必须点名 board_issue 工具落评论");
    assert!(p.contains("## 操作员附加指令\n先复核锚点证据"));

    // 无附加指令 / 纯空白指令 → 不出现操作员段（不造空段落）。
    let p2 = super::build_resume_prompt("NB-9", "标题甲", "in_review", archive, None);
    assert!(!p2.contains("操作员附加指令"));
    let p3 = super::build_resume_prompt("NB-9", "标题甲", "in_review", archive, Some("  \n "));
    assert!(!p3.contains("操作员附加指令"));
}

#[test]
fn test_board_resume_archive_path_shape() {
    let p = super::handoff_archive_path("C:/ws", "NB-12");
    let s = p.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
    assert!(s.ends_with("board/handoffs/NB-12.json"), "actual: {s}");
}

#[tokio::test]
async fn test_board_resume_surface_contract() {
    let dir = unique_dir("board-resume");
    let ctx = make_ctx_with_board(&dir);

    // 测试 ctx 无 agent_loop：装配性错误优先于数据错误（对齐 issue.draft_ac
    // 闸序）——缺参与有单两种入参都先撞「agent 未运行」。
    let e = dispatch(&ctx, "board.resume", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(e.contains("agent 未运行"), "actual: {e}");

    let store = ctx.state.board.as_ref().unwrap().store().clone();
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "停车单样例".into(),
            creator: nemesis_board::Actor::system("board"),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    let e = dispatch(
        &ctx,
        "board.resume",
        serde_json::json!({ "number": issue.number }),
    )
    .await
    .unwrap_err();
    assert!(e.contains("agent 未运行"), "actual: {e}");

    // 注册表：commands() 清单含 board.resume（漂移闸）。
    assert!(BoardHandler.commands().contains(&"board.resume"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// 恒定单轮文本回复 provider（resume 续做探针：无工具调用 → 单轮 Done）。
#[cfg(feature = "cluster")]
struct ResumeArchiveProbeProvider;

#[cfg(feature = "cluster")]
#[async_trait::async_trait]
impl LlmProvider for ResumeArchiveProbeProvider {
    async fn chat(
        &self,
        _: &str,
        _: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "续做探针：已复核现场".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 回归钉（2026-12-03「续做受理不熄等待徽标」）：board.resume 受理成功 =
/// 恢复类动作收口——活跃停车档案移入 archive/，needs_human 队列不再列出
/// 该单。此前 board.resume 是唯一漏归档的恢复入口：续做已发车、徽标恒亮，
/// 看板「等我决策」与「续做结论已落评论」并存自相矛盾。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn test_board_resume_acceptance_archives_active_handoff() {
    // HANDOFF_WORKSPACE 模块级 OnceLock（进程级单装配）：与 UA 停车档案
    // 测试竞争首装——PLAN_TEST_LOCK 严格串行，谁先谁定根，后者从槽位读回
    // 同根继续（board_resume 读取面 workspace = 本 ctx 的 dir = 槽位根，
    // 三面同一路径）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = match super::handoff_workspace_root() {
        Some(p) => {
            std::fs::create_dir_all(p).ok();
            p.clone()
        }
        None => {
            let d = unique_dir("board-resume-archive-ws");
            std::fs::create_dir_all(&d).unwrap();
            assert!(
                super::install_handoff_workspace(d.clone()),
                "未装态下首装恒成功"
            );
            d
        }
    };

    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    let al = Arc::new(AgentLoop::new(
        Box::new(ResumeArchiveProbeProvider),
        AgentConfig::default(),
    ));
    let ctx = agt_make_ctx_ex(
        &dir,
        nemesis_board::BoardService::new(store.clone(), NodeRole::Coordinator),
        None,
        Some(al),
        None,
    );

    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "续做归档钉".into(),
            creator: nemesis_board::Actor::system("board"),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();
    // 推进到 in_progress（needs_user 投影状态闸可达）+ 写活跃停车档案
    // （与 board_resume 读取面同一路径：workspace/board/handoffs/NB-x.json）。
    dispatch(
        &ctx,
        "issue.status",
        serde_json::json!({ "id": issue.id, "status": "in_progress" }),
    )
    .await
    .unwrap();
    let active = super::handoff_archive_path(&dir.to_string_lossy(), &issue.number);
    std::fs::create_dir_all(active.parent().unwrap()).unwrap();
    std::fs::write(
        &active,
        serde_json::json!({ "issue": issue.number, "reason": "UNSURE", "note": "现场注记" })
            .to_string(),
    )
    .unwrap();

    let out = dispatch(
        &ctx,
        "board.resume",
        serde_json::json!({ "number": issue.number }),
    )
    .await
    .expect("resume must be accepted")
    .expect("resume returns a payload");
    assert_eq!(out["accepted"], true);

    // 受理即归档：活跃位离场 + archive/ 留带时间戳副本。
    assert!(
        !active.exists(),
        "受理后活跃档案必须移入 archive/: {}",
        active.display()
    );
    let archived_dir = active.parent().unwrap().join("archive");
    let archived: Vec<String> = std::fs::read_dir(&archived_dir)
        .expect("archive/ 必须在场")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        archived.iter().any(|f| f.starts_with(&issue.number)),
        "archive/ 必须有该单副本: {archived:?}"
    );

    // needs_human 队列不再列出该单（读取面走同一槽位根）。
    let list = dispatch(&ctx, "board.needs_human.list", serde_json::json!({}))
        .await
        .expect("needs_human.list")
        .expect("needs_human payload");
    assert!(
        !list.to_string().contains(&issue.number),
        "队列不得再列出已续做单: {list}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// 收件箱重复根修回归钉：dashboard 操作者身份必须是固定
// "dashboard"，不得随 WS session 每连必换——否则每个页面会话以新 admin id
// 落订阅表（唯一键含 subscriber_id，去重失效）并永久累积，通知按订阅者扇出
// 同一事件 N 份（一次验收失败收件箱 6 份、全库 18 个历史
// admin 身份）。钉两层：ctx_actor 纯函数契约 + 端到端（同 ctx 不同 session
// 两次评论 → 订阅表仍只有一个 admin 行）。
#[tokio::test]
async fn test_ctx_actor_fixed_dashboard_identity() {
    let dir = unique_dir("ctx-actor-fixed");
    let mut ctx = make_ctx_with_board(&dir);
    ctx.session_id = "rotating-session-abc".into();
    let actor = super::ctx_actor(&ctx);
    assert_eq!(actor.kind, "admin");
    assert_eq!(
        actor.id, "dashboard",
        "admin id 必须固定，不得用 session_id"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_admin_subscriber_dedup_across_sessions() {
    let dir = unique_dir("admin-sub-dedup");
    let ctx = make_ctx_with_board(&dir);
    let store = require_board(&ctx).unwrap();

    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "订阅去重样例".into(),
            creator: nemesis_board::Actor::system("board"),
            ..nemesis_board::NewIssue::default()
        })
        .unwrap();

    // 同一 operator 两个不同 WS 会话各评论一次。
    let mut ctx_b = make_ctx_with_board(&dir);
    ctx_b.session_id = "another-session-xyz".into();
    for c in [&ctx, &ctx_b] {
        dispatch(
            c,
            "comment.add",
            serde_json::json!({ "issue_id": issue.id, "content": "op comment" }),
        )
        .await
        .unwrap();
    }

    let subs = store.list_subscribers(issue.id).unwrap();
    let admin_rows: Vec<_> = subs
        .iter()
        .filter(|s| s.subscriber.kind == "admin")
        .collect();
    assert_eq!(
        admin_rows.len(),
        1,
        "两个会话评论后 admin 订阅必须收敛为一行（固定身份），actual: {:?}",
        admin_rows
            .iter()
            .map(|s| &s.subscriber.id)
            .collect::<Vec<_>>()
    );
    assert_eq!(admin_rows[0].subscriber.id, "dashboard");

    let _ = std::fs::remove_dir_all(&dir);
}

// （引入）：duration_weighted_candidates 接线
//（匹配器榜 → 耗时次级重排）。核心重排语义（滑窗中位数/回落链/方向）由
// nemesis-board node_perf 单测覆盖；这里钉接线语义：单候选/无样本/跨类别
// 零干预 + 有样本时重排真实生效。

/// 播种一条完结派发耗时样本（insert 后 hold 秒再 finish，时长 = hold）。
/// `BoardStore.conn` 私有、跨 crate 无法回拨时间戳，快慢差用真实时钟
/// （1s vs 3s，间隔远超调度抖动；秒级粒度下 0 时长会被查询过滤）。
#[cfg(feature = "cluster")]
fn seed_dispatch_duration(
    store: &nemesis_board::BoardStore,
    issue_id: i64,
    task_id: &str,
    worker: &str,
    hold_secs: u64,
) {
    store
        .insert_dispatch(
            task_id,
            issue_id,
            worker,
            &nemesis_board::Actor::system("board"),
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(hold_secs));
    assert!(
        store
            .finish_dispatch(task_id, nemesis_board::models::dispatch_state::DONE)
            .unwrap(),
        "finish_dispatch 应命中 dispatched 态"
    );
}

#[cfg(feature = "cluster")]
#[test]
fn a1_duration_weighted_candidates_wiring() {
    let dir = unique_dir("a1-duration-wiring");
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();

    let prof = store
        .create_issue(nemesis_board::NewIssue {
            title: "职能单".to_string(),
            required_profession: Some("dev:cpp".to_string()),
            ..Default::default()
        })
        .unwrap();
    let plain = store
        .create_issue(nemesis_board::NewIssue {
            title: "无职能单".to_string(),
            ..Default::default()
        })
        .unwrap();

    // 单候选透传（<2 零干预，先于类别读取早退）。
    assert_eq!(
        super::duration_weighted_candidates(&store, &bare_issue(None, &[]), vec!["solo".into()]),
        vec!["solo".to_string()]
    );

    // 空仓零干预：无样本原序返回（零行为变化红线）。
    assert_eq!(
        super::duration_weighted_candidates(
            &store,
            &bare_issue(None, &[]),
            vec!["b".into(), "a".into()]
        ),
        vec!["b".to_string(), "a".to_string()]
    );

    // 真实样本：node-fast 3×1s（中位 1）vs node-slow 3×2s（中位 2），
    // 各达 MIN_WORKER_SAMPLES(=3) 才进 per-worker 预测面（欠采样者落
    // 类别全局中位数，1 样本/worker 会双双打平回原序）。
    for task in ["t-f1", "t-f2", "t-f3"] {
        seed_dispatch_duration(&store, prof.id, task, "node-fast", 1);
    }
    for task in ["t-s1", "t-s2", "t-s3"] {
        seed_dispatch_duration(&store, prof.id, task, "node-slow", 2);
    }

    // 有样本生效：慢者榜首 → 快者提前。
    let ranked = vec!["node-slow".to_string(), "node-fast".to_string()];
    assert_eq!(
        super::duration_weighted_candidates(&store, &prof, ranked.clone()),
        vec!["node-fast".to_string(), "node-slow".to_string()]
    );

    // 跨类别隔离：同批样本（dev:cpp）对无职能单（类别 "_"）零干预。
    assert_eq!(
        super::duration_weighted_candidates(&store, &plain, ranked),
        vec!["node-slow".to_string(), "node-fast".to_string()]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// autopilot cron 孤儿清理判据：按 `board-ap:{i64}` 全
// 形态判定（autopilot_id_from_job_name），保留命名空间外的撞名用户作业
// 不再被启动同步误删；真孤儿（整数形态 + 未注册）照常清理。

#[test]
fn autopilot_orphan_sweep_spares_user_collision_names_and_sweeps_real_orphans() {
    let dir = unique_dir("ap-sweep-collision");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    let cron_path = dir.join("cron.json").to_string_lossy().to_string();
    let cron = Arc::new(std::sync::Mutex::new(
        nemesis_cron::service::CronService::new(&cron_path),
    ));
    let sched = nemesis_cron::service::CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60000),
        expr: None,
        tz: None,
    };

    // ① 存量撞名作业：修复前用户面可创建 `board-ap:abc`（旧判据按前缀
    //    识别 → 会被启动同步当孤儿删除）。修复后用户面创建被保留命名
    //    空间拒绝，这里用内部旁路模拟存量数据。
    let svc = cron.lock().unwrap();
    let legacy = svc
        .add_job_internal(
            "board-ap:abc",
            sched.clone(),
            "用户消息",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    let plain = svc
        .add_job_internal(
            "plain-user-job",
            sched.clone(),
            "用户消息",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    drop(svc);

    // ② 两条真规则：一条存活，一条随后从 store 删除（造真孤儿）。
    let mk_ap = |name: &str| nemesis_board::NewAutopilot {
        mode: nemesis_board::models::AUTOPILOT_MODE_LIVE.to_string(),
        name: name.to_string(),
        cron: "0 9 * * *".to_string(),
        title: "周期任务 {date}".to_string(),
        description: String::new(),
        priority: priority::MEDIUM,
        project_id: None,
        target: String::new(),
        enabled: true,
        auto_plan: false,
        acceptance_criteria: None,
        session_key: None,
    };
    let ap_live = store.create_autopilot(&mk_ap("存活规则")).unwrap();
    let ap_orphan = store.create_autopilot(&mk_ap("将删除规则")).unwrap();
    sync_autopilot_jobs(&cron, &store).unwrap();
    let (live_job_id, orphan_job_id) = {
        let live = store.get_autopilot(ap_live.id).unwrap();
        let orphan = store.get_autopilot(ap_orphan.id).unwrap();
        (
            live.cron_job_id.clone().expect("存活规则应已装配"),
            orphan.cron_job_id.clone().expect("待删规则应已装配"),
        )
    };
    assert_ne!(live_job_id, orphan_job_id);

    store.remove_autopilot(ap_orphan.id).unwrap();
    sync_autopilot_jobs(&cron, &store).unwrap();

    // ③ 断言：真孤儿作业被清理；存量撞名/普通用户作业全部幸存；存活
    //    规则的作业保留。
    let after: Vec<(String, String)> = {
        let svc = cron.lock().unwrap();
        svc.list_jobs(true)
            .into_iter()
            .map(|j| (j.id, j.name))
            .collect()
    };
    assert!(
        !after.iter().any(|(id, _)| id == &orphan_job_id),
        "真孤儿作业应被清理: {after:?}"
    );
    for (id, label) in [
        (&legacy.id, "存量撞名作业 board-ap:abc"),
        (&plain.id, "普通用户作业"),
        (&live_job_id, "存活规则的作业"),
    ] {
        assert!(
            after.iter().any(|(jid, _)| jid == id),
            "{label} 不应被孤儿清理误删: {after:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// BUG-20261203-024 回归：启动同步死排程拒绝臂必须同步停用旧挂载 job——
// 否则存量 job 按 stale 旧排程继续触发；修回合法 cron 后经 sync 自动恢复。
#[test]
fn autopilot_sync_dead_schedule_disarms_stale_mounted_job() {
    let dir = unique_dir("ap-dead-sched-disarm");
    let store = Arc::new(BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    let cron_path = dir.join("cron.json").to_string_lossy().to_string();
    let cron = Arc::new(std::sync::Mutex::new(
        nemesis_cron::service::CronService::new(&cron_path),
    ));

    // ① 合法 cron 建规则并挂载。
    let ap = store
        .create_autopilot(&nemesis_board::NewAutopilot {
            mode: nemesis_board::models::AUTOPILOT_MODE_LIVE.to_string(),
            name: "死排程停用规则".to_string(),
            cron: "0 9 * * *".to_string(),
            title: "周期任务 {date}".to_string(),
            description: String::new(),
            priority: priority::MEDIUM,
            project_id: None,
            target: String::new(),
            enabled: true,
            auto_plan: false,
            acceptance_criteria: None,
            session_key: None,
        })
        .unwrap();
    sync_autopilot_jobs(&cron, &store).unwrap();
    let job_id = store
        .get_autopilot(ap.id)
        .unwrap()
        .cron_job_id
        .expect("合法规则应已挂载");
    {
        let svc = cron.lock().unwrap();
        let job = svc.get_job(&job_id).expect("挂载作业在场");
        assert!(job.enabled, "挂载作业初始应启用");
        assert!(job.state.next_run_at_ms.is_some(), "启用作业应有 next_run");
    }

    // ② store 层直改死排程（模拟手工改库/旧版本落库——WSAPI/CLI 入口有
    //    validate_autopilot_schedule 前置，只有这条路径可达）。再 sync：
    //    挂载拒绝（Err 被 sync 吞为 warn 跳过），但旧挂载必须被停用。
    store
        .update_autopilot(
            ap.id,
            &nemesis_board::AutopilotPatch {
                cron: Some("0 0 30 2 *".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    sync_autopilot_jobs(&cron, &store).unwrap();
    let disarmed_updated_at = {
        let svc = cron.lock().unwrap();
        let job = svc.get_job(&job_id).expect("拒绝臂不应删作业");
        assert!(!job.enabled, "死排程拒绝臂应停用旧挂载（BUG-20261203-024）");
        assert!(
            job.state.next_run_at_ms.is_none(),
            "停用作业不应有 next_run: {:?}",
            job.state.next_run_at_ms
        );
        job.updated_at_ms
    };

    // ②b 幂等：旧挂载已停用时再次 sync 不应重复 patch 落盘。
    std::thread::sleep(std::time::Duration::from_millis(5));
    sync_autopilot_jobs(&cron, &store).unwrap();
    {
        let svc = cron.lock().unwrap();
        let job = svc.get_job(&job_id).expect("重复 sync 后作业仍在");
        assert!(!job.enabled);
        assert_eq!(
            job.updated_at_ms, disarmed_updated_at,
            "已停用作业重复 sync 不应 spurious 写盘"
        );
    }

    // ③ 恢复：cron 改回合法 → sync 走 patch 臂重新启用。
    store
        .update_autopilot(
            ap.id,
            &nemesis_board::AutopilotPatch {
                cron: Some("0 10 * * *".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    sync_autopilot_jobs(&cron, &store).unwrap();
    {
        let svc = cron.lock().unwrap();
        let job = svc.get_job(&job_id).expect("恢复后作业在场");
        assert!(job.enabled, "修回合法 cron 后应自动恢复挂载");
        assert!(job.state.next_run_at_ms.is_some());
    }

    // ④ 非法语法 cron 同样过 cron_expr_can_fire=false 拒绝臂，旧挂载同样被停用。
    store
        .update_autopilot(
            ap.id,
            &nemesis_board::AutopilotPatch {
                cron: Some("not-a-cron".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    sync_autopilot_jobs(&cron, &store).unwrap();
    {
        let svc = cron.lock().unwrap();
        let job = svc.get_job(&job_id).expect("非法语法拒绝臂不应删作业");
        assert!(!job.enabled, "非法语法 cron 拒绝臂也应停用旧挂载");
        assert!(job.state.next_run_at_ms.is_none());
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn autopilot_id_from_job_name_shape_unit() {
    assert_eq!(autopilot_id_from_job_name("board-ap:42"), Some(42));
    assert_eq!(autopilot_id_from_job_name("board-ap:0"), Some(0));
    // 非整数形态 / 负数 / 前缀异形 / 无后缀 → 非 autopilot 作业。
    assert_eq!(autopilot_id_from_job_name("board-ap:abc"), None);
    // 负数也是整数形态（i64 parse 接受）——解析出 Some(-1) 无害：规则 id
    // 是自增正整数，get_autopilot(-1) 必不命中，消费侧自然失败。
    assert_eq!(autopilot_id_from_job_name("board-ap:-1"), Some(-1));
    assert_eq!(autopilot_id_from_job_name("my-board-ap:5"), None);
    assert_eq!(autopilot_id_from_job_name("board-ap:"), None);
    assert_eq!(autopilot_id_from_job_name("memory-dreaming:sweep"), None);
}

/// 聚合口径：escalated（档案在场 / 🤷 评论兜底）、fused（🛑）、
/// plan_failed（拆解失败/超时）、shadow（影子规则待 promote）四组各就位；
/// 终态排除 + 排他归组（escalated 优先）+ 未触发组为空。
#[test]
fn aggregate_needs_human_four_groups() {
    use nemesis_board::models::{AUTOPILOT_MODE_SHADOW, CommentType, NewComment};
    let dir = unique_dir("needs-human-agg");
    let store = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let actor = nemesis_board::assignment::Actor::system("board");
    let mk_issue = |title: &str| {
        store
            .create_issue(nemesis_board::NewIssue {
                title: title.into(),
                ..Default::default()
            })
            .unwrap()
    };
    let sys_comment = |id: i64, content: &str| {
        store
            .add_comment(NewComment {
                issue_id: id,
                author: actor.clone(),
                content: content.into(),
                parent_id: None,
                ctype: CommentType::System,
            })
            .unwrap();
    };

    // escalated：in_review + 停车档案在场（needs_user 同源）。
    let e = mk_issue("档案待裁决");
    store
        .transition_issue(e.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(e.id, IssueStatus::InReview, &actor)
        .unwrap();
    // escalated 备份信号：in_progress + 🤷 评论（评审侧故障转人工）。
    let e2 = mk_issue("评审故障转人工");
    store
        .transition_issue(e2.id, IssueStatus::InProgress, &actor)
        .unwrap();
    sys_comment(e2.id, "🤷 验收 agent 无法定案，请人工裁决");
    // fused：🛑 冻结评论。
    let f = mk_issue("重派熔断");
    sys_comment(f.id, "🛑 连续失败超限；冻结转人工处置。（task t-1）");
    // plan_failed：拆解失败评论。
    let p = mk_issue("拆解失败");
    sys_comment(
        p.id,
        "❌ planner 拆解失败（链内重试已耗尽）：核查模型端点后手动重拆",
    );
    // 终态排除：done + 🛑 也不入组。
    let done = mk_issue("已收口但带熔断评论");
    sys_comment(done.id, "🛑 冻结");
    store
        .transition_issue(done.id, IssueStatus::Done, &actor)
        .unwrap();
    // 干净单不入组。
    let _clean = mk_issue("正常在跑");
    // 排他归组：档案在场 + 🛑 评论并存 → escalated（优先级）。
    let both = mk_issue("档案与熔断并存");
    store
        .transition_issue(both.id, IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(both.id, IssueStatus::InReview, &actor)
        .unwrap();
    sys_comment(both.id, "🛑 冻结转人工处置");

    let mut handoffs = std::collections::HashMap::new();
    handoffs.insert(e.number.clone(), handoff_map_entry(&e.number, "budget"));
    handoffs.insert(
        both.number.clone(),
        handoff_map_entry(&both.number, "budget"),
    );
    let out = super::aggregate_needs_human(&store, &handoffs).unwrap();
    let g = &out["groups"];
    let esc = g["escalated"].as_array().unwrap();
    assert_eq!(
        esc.len(),
        3,
        "escalated 应收档案单 + 🤷 单 + 并存单：{esc:?}"
    );
    let numbers: Vec<&str> = esc.iter().map(|r| r["number"].as_str().unwrap()).collect();
    assert!(numbers.contains(&e.number.as_str()));
    assert!(numbers.contains(&e2.number.as_str()));
    assert!(numbers.contains(&both.number.as_str()));
    // needs_user 投影只在档案在场单上非 null。
    let e_row = esc
        .iter()
        .find(|r| r["number"] == e.number.as_str())
        .unwrap();
    assert_eq!(e_row["needs_user"]["stop_kind"], "budget");
    let e2_row = esc
        .iter()
        .find(|r| r["number"] == e2.number.as_str())
        .unwrap();
    assert!(e2_row["needs_user"].is_null());
    let fu = g["fused"].as_array().unwrap();
    assert_eq!(fu.len(), 1, "fused 只收 🛑 非终态单：{fu:?}");
    assert_eq!(fu[0]["number"], f.number.as_str());
    assert!(
        fu[0]["reason"].as_str().unwrap().contains("冻结"),
        "reason 摘要应来自最后 system 评论"
    );
    let pf = g["plan_failed"].as_array().unwrap();
    assert_eq!(pf.len(), 1, "plan_failed 只收拆解失败单：{pf:?}");
    assert_eq!(pf[0]["number"], p.number.as_str());
    // shadow：影子规则触发过才入组；live 规则 / 未触发的影子规则不入。
    let sh_id = store
        .create_autopilot(&nemesis_board::NewAutopilot {
            name: "影子规则".into(),
            cron: "0 9 * * *".into(),
            title: "shadow {date}".into(),
            description: String::new(),
            priority: 1,
            project_id: None,
            target: String::new(),
            enabled: true,
            auto_plan: false,
            acceptance_criteria: None,
            session_key: None,
            mode: AUTOPILOT_MODE_SHADOW.to_string(),
        })
        .unwrap()
        .id;
    let live_id = store
        .create_autopilot(&nemesis_board::NewAutopilot {
            name: "全真规则".into(),
            cron: "0 10 * * *".into(),
            title: "live {date}".into(),
            description: String::new(),
            priority: 1,
            project_id: None,
            target: String::new(),
            enabled: true,
            auto_plan: false,
            acceptance_criteria: None,
            session_key: None,
            mode: nemesis_board::models::AUTOPILOT_MODE_LIVE.to_string(),
        })
        .unwrap()
        .id;
    store.mark_autopilot_run(sh_id).unwrap();
    store.mark_autopilot_run(live_id).unwrap();
    let out2 = super::aggregate_needs_human(&store, &handoffs).unwrap();
    let sh = out2["groups"]["shadow"].as_array().unwrap();
    assert_eq!(sh.len(), 1, "shadow 只收触发过的影子规则：{sh:?}");
    assert_eq!(sh[0]["name"], "影子规则");
    assert_eq!(
        out2["total"], 6,
        "3 escalated + 1 fused + 1 plan_failed + 1 shadow——实际 {out2}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 归档项目的信号单不入 needs-human 四组（读面投影：归档是可恢复的暂停，
/// 不是丢弃——恢复项目后原样回来；对照组散单同形态照常入组）。
#[test]
fn aggregate_needs_human_excludes_archived_projects() {
    use nemesis_board::models::{CommentType, NewComment};
    let dir = unique_dir("needs-human-arch");
    let store = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let actor = nemesis_board::assignment::Actor::system("board");
    let mk_issue = |title: &str, project_id: Option<i64>| {
        store
            .create_issue(nemesis_board::NewIssue {
                title: title.into(),
                project_id,
                ..Default::default()
            })
            .unwrap()
    };
    let sys_comment = |id: i64, content: &str| {
        store
            .add_comment(NewComment {
                issue_id: id,
                author: actor.clone(),
                content: content.into(),
                parent_id: None,
                ctype: CommentType::System,
            })
            .unwrap();
    };

    // 归档项目：项目内两形态信号单（🤷 escalated + 🛑 fused）。
    let project = store
        .create_project(
            "归档信号项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let arch_escalated = mk_issue("归档项目待裁决", Some(project.id));
    store
        .transition_issue(arch_escalated.id, IssueStatus::InProgress, &actor)
        .unwrap();
    sys_comment(arch_escalated.id, "🤷 验收 agent 无法定案，请人工裁决");
    let arch_fused = mk_issue("归档项目熔断", Some(project.id));
    sys_comment(arch_fused.id, "🛑 冻结转人工处置");

    // 散单对照组：同形态信号，必须照常入组。
    let loose_escalated = mk_issue("散单待裁决", None);
    store
        .transition_issue(loose_escalated.id, IssueStatus::InProgress, &actor)
        .unwrap();
    sys_comment(loose_escalated.id, "🤷 无法定案");
    let loose_fused = mk_issue("散单熔断", None);
    sys_comment(loose_fused.id, "🛑 冻结转人工处置");

    // 归档落位（信号单先建后归档：模拟用户先归档、单子带着信号留下的时序）。
    store
        .update_project(
            project.id,
            &nemesis_board::models::ProjectPatch {
                status: Some("archived".into()),
                ..Default::default()
            },
        )
        .unwrap();

    let out = super::aggregate_needs_human(&store, &std::collections::HashMap::new()).unwrap();
    let g = &out["groups"];
    let serialized = serde_json::to_string(g).unwrap();
    assert!(
        !serialized.contains(arch_escalated.number.as_str()),
        "归档项目 escalated 信号单不得入组：{serialized}"
    );
    assert!(
        !serialized.contains(arch_fused.number.as_str()),
        "归档项目 fused 信号单不得入组：{serialized}"
    );
    let esc = g["escalated"].as_array().unwrap();
    assert_eq!(esc.len(), 1, "escalated 只收散单对照：{esc:?}");
    assert_eq!(esc[0]["number"], loose_escalated.number.as_str());
    let fu = g["fused"].as_array().unwrap();
    assert_eq!(fu.len(), 1, "fused 只收散单对照：{fu:?}");
    assert_eq!(fu[0]["number"], loose_fused.number.as_str());
    assert_eq!(out["total"], 2, "total 也只计散单对照：{out}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261125-080 回归锁：WSAPI 三入口 priority 越界 loud 拒绝——旧形态
/// 裸 `as_i64 → as i32` 把 2^31 截断成负优先级入库（store 层无二次校验）。
#[test]
fn wsapi_priority_out_of_range_rejected_all_entries() {
    let bad = serde_json::json!(2147483648i64); // 2^31：截断后 = i32::MIN

    // issue.create（build_new_issue，agent 工具复用同一入口）。
    let err = build_new_issue(
        &serde_json::json!({ "title": "t", "priority": bad }),
        Actor::admin("s"),
    )
    .unwrap_err();
    assert!(err.contains("out of range"), "{err}");

    // issue.update（build_patch）。
    let err = build_patch(&serde_json::json!({ "id": 1, "priority": bad })).unwrap_err();
    assert!(err.contains("out of range"), "{err}");

    // issue.list 过滤（build_filter）。
    let err = build_filter(&serde_json::json!({ "priority": bad })).unwrap_err();
    assert!(err.contains("out of range"), "{err}");

    // autopilot create/update 同域校验（parse_priority 单一真相源侧已在
    // nemesis-board models/tests 矩阵钉死，此处只钉 WSAPI 三入口拒收）。

    // 缺省语义不变：缺席/null 照旧回落/透传。
    let ni = build_new_issue(&serde_json::json!({ "title": "t" }), Actor::admin("s")).unwrap();
    assert_eq!(ni.priority, nemesis_board::models::priority::MEDIUM);
    let patch = build_patch(&serde_json::json!({ "id": 1 })).unwrap();
    assert_eq!(patch.priority, None);
    let f = build_filter(&serde_json::json!({})).unwrap();
    assert_eq!(f.priority, None);
}

// ---------------------------------------------------------------------------
// 执行团队双档（v29）：WSAPI 表面契约——issue.create 可选入参 / 双 set
// 命令 / 非法值前置拒绝 / 窗口闸错误透传 / commands() 注册。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsapi_execution_create_param_and_set_commands() {
    let dir = unique_dir("exec-wsapi");
    let ctx = make_ctx_with_board(&dir);

    // project.create 带 execution=cluster → 项目落集群档。
    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "集群档项目", "execution": "cluster" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["project"]["execution"], "cluster");

    // issue.create 不带 execution = 未表态（null 投影）。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "未表态单" }),
    )
    .await
    .unwrap()
    .unwrap();
    let issue_id = out["issue"]["id"].as_i64().unwrap();
    assert!(
        out["issue"]["execution"].is_null(),
        "未表态投影为 null: {}",
        out["issue"]["execution"]
    );

    // issue.create 显式 execution=local。
    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "显式本地单", "execution": "local" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issue"]["execution"], "local");

    // issue.set_execution 改档（todo 窗口内）。
    let out = dispatch(
        &ctx,
        "issue.set_execution",
        serde_json::json!({ "id": issue_id, "execution": "cluster" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["issue"]["execution"], "cluster");

    // 清除回继承（execution=null）。
    let out = dispatch(
        &ctx,
        "issue.set_execution",
        serde_json::json!({ "id": issue_id, "execution": serde_json::Value::Null }),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(out["issue"]["execution"].is_null());

    // project.set_execution 改档。
    let projects = dispatch(&ctx, "project.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    let pid = projects["projects"][0]["id"].as_i64().unwrap();
    let out = dispatch(
        &ctx,
        "project.set_execution",
        serde_json::json!({ "id": pid, "execution": "local" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["project"]["execution"], "local");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn wsapi_execution_rejects_unknown_value_before_side_effects() {
    let dir = unique_dir("exec-reject");
    let ctx = make_ctx_with_board(&dir);

    // issue.create 非法值：拒绝 + 不留半成品（issue.list 只有 0 条）。
    let err = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "t", "execution": "hybrid" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("local/cluster"), "{err}");
    let out = dispatch(&ctx, "issue.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["issues"].as_array().unwrap().len(), 0, "零副作用");

    // project.create 非法值：脚手架/库行都不产生。
    let err = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "坏档项目", "execution": 42 }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("local") || err.contains("cluster"), "{err}");
    let out = dispatch(&ctx, "project.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        out["projects"].as_array().map(|a| a.len()).unwrap_or(0),
        0,
        "项目零残留"
    );

    // issue.set_execution 非法值 + 不存在单。
    let err = dispatch(
        &ctx,
        "issue.set_execution",
        serde_json::json!({ "id": 999, "execution": "manager_self" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("local/cluster"), "{err}");

    // project.set_execution 缺 execution（必填，无清除语义）。
    let err = dispatch(
        &ctx,
        "project.set_execution",
        serde_json::json!({ "id": 1 }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("execution"), "{err}");

    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// 项目类型（v30）：WSAPI 表面契约——显式值写入 / 缺省落默认 / 未知值建项
// 目前零副作用拒绝 / project.update 不触碰该字段（创建后不可变）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wsapi_project_type_explicit_default_and_immutable() {
    let dir = unique_dir("ptype-wsapi");
    let ctx = make_ctx_with_board(&dir);

    // 显式 project_type=project-dev → 写入 + 回读保真。
    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "显式类型项目", "project_type": "project-dev" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["project"]["project_type"], "project-dev");

    // 缺省（无键）→ 默认「项目开发」。
    let out = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "缺省类型项目" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["project"]["project_type"], "project-dev");
    let pid = out["project"]["id"].as_i64().unwrap();

    // project.update（改名/改描述）不触碰项目类型——创建后不可变。
    let out = dispatch(
        &ctx,
        "project.update",
        serde_json::json!({ "id": pid, "name": "改名后项目" }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        out["project"]["project_type"], "project-dev",
        "update 不触碰项目类型"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn wsapi_project_type_rejects_unknown_before_side_effects() {
    let dir = unique_dir("ptype-reject");
    let ctx = make_ctx_with_board(&dir);

    let err = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "坏类型项目", "project_type": "bug-fix" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("project-dev"), "{err}");
    assert!(
        err.contains("不可修改"),
        "错误提示点名创建后不可修改：{err}"
    );

    // 零副作用：脚手架/库行都不产生。
    let out = dispatch(&ctx, "project.list", serde_json::json!({}))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        out["projects"].as_array().map(|a| a.len()).unwrap_or(0),
        0,
        "项目零残留"
    );

    // 非字符串非 null 类型同样拒绝。
    let err = dispatch(
        &ctx,
        "project.create",
        serde_json::json!({ "name": "数值类型项目", "project_type": 42 }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("字符串"), "{err}");

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn wsapi_execution_window_gate_error_passthrough() {
    let dir = unique_dir("exec-window");
    let ctx = make_ctx_with_board(&dir);

    let out = dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "在途单" }),
    )
    .await
    .unwrap()
    .unwrap();
    let id = out["issue"]["id"].as_i64().unwrap();
    dispatch(
        &ctx,
        "issue.status",
        serde_json::json!({ "id": id, "status": "in_progress" }),
    )
    .await
    .unwrap()
    .unwrap();

    // 在途改档：store 窗口闸错误原样透传给前端（在途必拦）。
    let err = dispatch(
        &ctx,
        "issue.set_execution",
        serde_json::json!({ "id": id, "execution": "cluster" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("backlog/todo"), "{err}");
    assert!(err.contains("在途") || err.contains("reopen"), "{err}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn wsapi_execution_commands_registered() {
    let cmds = BoardHandler.commands();
    assert!(cmds.contains(&"issue.set_execution"));
    assert!(cmds.contains(&"project.set_execution"));
}

// ---------------------------------------------------------------------------
// 挑战回路批 6（人工通道）回归锁：AC-11 挂起闸 + C 线意图哈希双向警告 +
// 行内编辑保存并重派 + 驳回回灌（challenge.reject）
// ---------------------------------------------------------------------------

/// 挑战挂起夹具：源单 Blocked + 活跃修订单子单（origin=challenge_amendment，
/// 未终态）——AC-11 挂起闸 / challenge.reject / 挂起期编辑拒绝共用。
#[cfg(feature = "cluster")]
fn seed_challenge_suspended(
    store: &Arc<BoardStore>,
    title: &str,
) -> (nemesis_board::Issue, nemesis_board::Issue) {
    let src = store
        .create_issue(nemesis_board::NewIssue {
            title: title.into(),
            description: "原始需求描述".into(),
            ..Default::default()
        })
        .expect("seed source issue");
    store
        .transition_issue(src.id, IssueStatus::Blocked, &Actor::system("t"))
        .expect("block source");
    let order = store
        .create_issue(nemesis_board::NewIssue {
            title: format!("修订：{title}"),
            parent_issue_id: Some(src.id),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: nemesis_board::AMENDMENT_ORIGIN_TYPE.into(),
                origin_id: src.number.clone(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .expect("seed amendment order");
    (src, order)
}

/// 写停车档案（挑战终局停车形态；`intent_hash` 显式给定，None = 旧版
/// 档案无哈希键形态）。
#[cfg(feature = "cluster")]
fn write_parked_handoff(
    ws: &std::path::Path,
    src: &nemesis_board::Issue,
    intent_hash: Option<&str>,
) {
    let spec = nemesis_board::handoff::HandoffSpec {
        stop_kind: "challenge_budget_exhausted",
        suggested_action: "manual_check",
        hint: "挑战修订预算耗尽停车（诊断包见档案）".into(),
        resume_entry: "issue.edit_and_dispatch / challenge.reject".into(),
        environment: serde_json::json!({}),
        attempted: vec![],
    };
    nemesis_board::handoff::write_handoff_with_intent(
        ws,
        &src.number,
        src.id,
        &spec,
        vec![],
        intent_hash,
    )
    .expect("write handoff");
}

/// AC-11 回归锁：挑战挂起期人工翻状态（issue.status）/ 拖拽（issue.move）/
/// 直接重派（issue.dispatch）一律被拒，文案点名「挑战处理中」与唯一否决
/// 出口（评审自动恢复 / 驳回挑战并带反馈重派）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn challenge_suspend_blocks_status_move_and_dispatch() {
    let dir = unique_dir("ch-suspend-guards");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let (src, order) = seed_challenge_suspended(&store, "挂起期闸");

    // issue.status：人工翻状态拒绝，单据原状态不动。
    let err = dispatch(
        &ctx,
        "issue.status",
        serde_json::json!({ "id": src.id, "status": "todo" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("挑战处理中"), "{err}");
    assert!(err.contains(&order.number), "文案点名活跃修订单：{err}");
    assert!(
        err.contains("驳回挑战并带反馈重派"),
        "文案点名唯一否决出口：{err}"
    );
    assert_eq!(
        store.get_issue(src.id).unwrap().status,
        IssueStatus::Blocked,
        "挂起闸必须零副作用"
    );

    // issue.move：拖拽跨列 = 状态转移，同拒。
    let err = dispatch(
        &ctx,
        "issue.move",
        serde_json::json!({ "id": src.id, "status": "todo", "position": 1 }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("挑战处理中"), "{err}");

    // issue.dispatch：直接重派同拒（dispatch_gates 挑战挂起专属文案，
    // 不是通用 blocked 文案——挂起语义要自解释）。
    // BUG-20261210-012：self 目标路由分臂先于挂起闸（core 入口单点），
    // 执行器缺席会在闸前报「本地执行器未装配」——nextest 一测一进程下
    // 注册表必空（共享进程 cargo test 里兄弟测试先注册过 = 本地假绿），
    // 须持注册表互斥锁 + 重注册执行器过路由达闸（闸拒 = 零发车）。
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let _submits = shared_local_executor();
    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": src.id, "target": "self" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("挑战处理中"), "{err}");
    assert!(
        !err.contains("处于 blocked 状态"),
        "挑战挂起必须是专属文案而非通用状态文案：{err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// C 线（意图已变化臂）：停车后改过需求 → 手动重派先拦截确认
/// （`confirmation_required`，零副作用不派发不解挂），带 `confirm_intent`
/// 重发才照常派发，且审计评论留痕（需求已变化）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn manual_dispatch_intent_changed_warns_then_confirms() {
    // 注册表/派发全局是进程级共享：与派发测试族全程互斥（既有纪律）。
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let submits = shared_local_executor();

    let dir = unique_dir("ch-intent-changed");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let src = store
        .create_issue(nemesis_board::NewIssue {
            title: "停车后改需求".into(),
            description: "原始需求".into(),
            ..Default::default()
        })
        .unwrap();
    let ws = std::path::PathBuf::from(ctx.state.workspace.as_deref().unwrap());
    // 停车哈希 ≠ 当前指纹（64 个 0 与真实 SHA-256 撞不上）。
    write_parked_handoff(&ws, &src, Some(&"0".repeat(64)));
    let baseline = { submits.0.lock().unwrap().len() };

    // 第一次派发：意图已变化 → 确认拦截，零副作用。
    let out = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": src.id, "target": "self" }),
    )
    .await
    .expect("确认拦截不是错误，是确认载荷")
    .unwrap();
    assert_eq!(out["confirmation_required"], true, "{out}");
    assert_eq!(out["require"], "confirm_intent");
    assert_eq!(out["reason"], "intent_changed");
    assert!(
        out["message"].as_str().unwrap().contains("需求已变化"),
        "{out}"
    );
    assert!(
        out["parked_intent_hash"].is_string() && out["current_intent_hash"].is_string(),
        "变化臂带前后哈希供前端展示：{out}"
    );
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(calls.len(), baseline, "确认拦截不得产生派发");
    }
    assert_ne!(
        store.get_issue(src.id).unwrap().status,
        IssueStatus::InProgress,
        "确认拦截不得推进状态"
    );

    // 确认重发：照常派发 + 审计评论留痕。
    let out = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": src.id, "target": "self", "confirm_intent": true }),
    )
    .await
    .expect("confirmed dispatch must succeed")
    .unwrap();
    assert_eq!(out["dispatched"], true, "{out}");
    assert_eq!(
        store.get_issue(src.id).unwrap().status,
        IssueStatus::InProgress
    );
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(calls.len(), baseline + 1, "确认后派发恰好一次");
    }
    let comments = store.list_comments(src.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("人工重派确认：需求已变化")),
        "确认必须审计留痕：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// C 线（需求未变 + 已终结链臂）：停车哈希一致但链账本有终结链 → 拦截
/// 提示原样重派预计同样失败（NB-12 五连原样重放解药），确认后才放行。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn manual_dispatch_unchanged_with_terminal_chain_warns_then_confirms() {
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let submits = shared_local_executor();

    let dir = unique_dir("ch-unchanged-chain");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let src = store
        .create_issue(nemesis_board::NewIssue {
            title: "原样重放陷阱".into(),
            description: "原始需求".into(),
            ..Default::default()
        })
        .unwrap();
    let ws = std::path::PathBuf::from(ctx.state.workspace.as_deref().unwrap());
    let current = nemesis_board::intent_fingerprint_in_store(&store, &src, Some("self"));
    write_parked_handoff(&ws, &src, Some(&current));
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(src.id, src.id);
    ledger.close_chain(src.id, "failed");
    let baseline = { submits.0.lock().unwrap().len() };

    // 未确认：拦截 + 链数投影。
    let out = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": src.id, "target": "self" }),
    )
    .await
    .expect("确认拦截不是错误")
    .unwrap();
    assert_eq!(out["confirmation_required"], true, "{out}");
    assert_eq!(out["reason"], "unchanged_with_terminal_chain");
    assert_eq!(out["terminal_chain_count"], 1, "{out}");
    assert!(
        out["message"]
            .as_str()
            .unwrap()
            .contains("原样重派预计同样失败"),
        "{out}"
    );
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(calls.len(), baseline, "确认拦截不得产生派发");
    }

    // 确认重发：放行 + 审计评论（风险已知留痕）。
    let out = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": src.id, "target": "self", "confirm_intent": true }),
    )
    .await
    .expect("confirmed dispatch must succeed")
    .unwrap();
    assert_eq!(out["dispatched"], true, "{out}");
    let comments = store.list_comments(src.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("需求未变且已有 1 条终结挑战链")),
        "确认必须审计留痕：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 行内编辑防呆臂：`issue.edit_and_dispatch` 免「需求已变化」警告，但
/// 若补丁未真改意图字段（title 不进指纹）且存在终结链 → 仍提示原样重派
/// 警告（改单动作不构成对原样重放风险的知情确认）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn edit_and_dispatch_anti_footgun_unchanged_intent_still_warns() {
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let submits = shared_local_executor();

    let dir = unique_dir("ch-edit-antifootgun");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let src = store
        .create_issue(nemesis_board::NewIssue {
            title: "改标题不改意图".into(),
            description: "原始需求".into(),
            ..Default::default()
        })
        .unwrap();
    let ws = std::path::PathBuf::from(ctx.state.workspace.as_deref().unwrap());
    let current = nemesis_board::intent_fingerprint_in_store(&store, &src, Some("self"));
    write_parked_handoff(&ws, &src, Some(&current));
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(src.id, src.id);
    ledger.close_chain(src.id, "failed");
    let baseline = { submits.0.lock().unwrap().len() };

    // 只改 title（不进意图指纹）→ 防呆臂仍拦。
    let out = dispatch(
        &ctx,
        "issue.edit_and_dispatch",
        serde_json::json!({ "id": src.id, "title": "新标题", "target": "self" }),
    )
    .await
    .expect("确认拦截不是错误")
    .unwrap();
    assert_eq!(out["confirmation_required"], true, "{out}");
    assert_eq!(out["reason"], "unchanged_with_terminal_chain", "{out}");
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(calls.len(), baseline, "确认拦截不得产生派发");
    }

    // 确认重发：放行（title 补丁保持生效——编辑先落盘语义）。
    let out = dispatch(
        &ctx,
        "issue.edit_and_dispatch",
        serde_json::json!({
            "id": src.id, "title": "新标题", "target": "self", "confirm_intent": true
        }),
    )
    .await
    .expect("confirmed dispatch must succeed")
    .unwrap();
    assert_eq!(out["dispatched"], true, "{out}");
    assert_eq!(store.get_issue(src.id).unwrap().title, "新标题");
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(calls.len(), baseline + 1, "确认后派发恰好一次");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// 行内编辑 happy path：意图真改（description 进指纹）+ skip 旗标 →
/// 「需求已变化」警告豁免，编辑落盘 + 重派一气呵成。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn edit_and_dispatch_happy_path_updates_and_dispatches() {
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let submits = shared_local_executor();

    let dir = unique_dir("ch-edit-happy");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let src = store
        .create_issue(nemesis_board::NewIssue {
            title: "行内编辑重派".into(),
            description: "原始需求".into(),
            ..Default::default()
        })
        .unwrap();
    let ws = std::path::PathBuf::from(ctx.state.workspace.as_deref().unwrap());
    write_parked_handoff(&ws, &src, Some(&"0".repeat(64)));
    let baseline = { submits.0.lock().unwrap().len() };

    let out = dispatch(
        &ctx,
        "issue.edit_and_dispatch",
        serde_json::json!({ "id": src.id, "description": "改后的需求", "target": "self" }),
    )
    .await
    .expect("改单即知情确认，不得拦截")
    .unwrap();
    assert!(
        out.get("confirmation_required").is_none(),
        "意图真改走知情确认豁免，不得弹确认：{out}"
    );
    assert_eq!(out["dispatched"], true, "{out}");
    assert_eq!(
        store.get_issue(src.id).unwrap().description,
        "改后的需求",
        "编辑必须先落盘"
    );
    assert_eq!(
        store.get_issue(src.id).unwrap().status,
        IssueStatus::InProgress
    );
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(calls.len(), baseline + 1);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// 挂起期编辑拒绝（批 6 挂起闸对第三通道的覆盖）：挑战处理中禁止行内
/// 编辑旁落——且拒绝发生在任何落盘之前（description 原样、修订单仍活跃）。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn edit_and_dispatch_rejected_when_challenge_suspended_before_mutation() {
    let dir = unique_dir("ch-edit-suspended");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let (src, _order) = seed_challenge_suspended(&store, "挂起期编辑");

    let err = dispatch(
        &ctx,
        "issue.edit_and_dispatch",
        serde_json::json!({ "id": src.id, "description": "人工篡改", "target": "self" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("挑战处理中"), "{err}");
    assert_eq!(
        store.get_issue(src.id).unwrap().description,
        "原始需求描述",
        "挂起拒绝必须发生在编辑落盘之前"
    );
    assert!(
        super::active_amendment_child(&store, src.id).is_some(),
        "修订单保持活跃"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 驳回回灌 happy path（拍板 #3）：非空 reason 必填 → 修订单取消 + 链
/// 收口 settled + 源单解挂带反馈重派 + 双侧评论留痕。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn challenge_reject_happy_path_cancels_order_and_redispatches_with_feedback() {
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let submits = shared_local_executor();

    let dir = unique_dir("ch-reject-happy");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let (src, order) = seed_challenge_suspended(&store, "驳回回灌");
    let ws = std::path::PathBuf::from(ctx.state.workspace.as_deref().unwrap());
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(src.id, order.id);
    let baseline = { submits.0.lock().unwrap().len() };

    let out = dispatch(
        &ctx,
        "challenge.reject",
        serde_json::json!({
            "number": src.number,
            "reason": "  挑战误报：AC 已含该约束  ",
            "target": "self",
        }),
    )
    .await
    .expect("驳回必须成功")
    .unwrap();
    assert_eq!(out["rejected"], true, "{out}");
    assert_eq!(out["cancelled_order"], order.number.as_str(), "{out}");
    assert_eq!(
        out["feedback"], "挑战误报：AC 已含该约束",
        "reason 必须 trim 后回灌"
    );
    assert_eq!(out["redispatched"], true, "{out}");

    // 修订单终态 + 源单解挂并派出。
    assert_eq!(
        store.get_issue(order.id).unwrap().status,
        IssueStatus::Cancelled
    );
    assert_eq!(
        store.get_issue(src.id).unwrap().status,
        IssueStatus::InProgress
    );
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(calls.len(), baseline + 1, "反馈重派恰好一次");
    }

    // 链收口 settled（人工裁定挑战不成立）。
    let ledger2 = nemesis_board::ChallengeChainLedger::load(&ws);
    let chains = ledger2.chains_for(src.id);
    assert_eq!(chains.len(), 1);
    assert_eq!(chains[0].state, "settled");

    // 评论留痕：源单带驳回反馈全文，修订单带取消原因。
    let src_comments = store.list_comments(src.id).unwrap();
    assert!(
        src_comments.iter().any(|c| {
            c.content.contains("挑战已人工驳回") && c.content.contains("挑战误报：AC 已含该约束")
        }),
        "源单必须留驳回反馈：{:?}",
        src_comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let order_comments = store.list_comments(order.id).unwrap();
    assert!(
        order_comments
            .iter()
            .any(|c| c.content.contains("修订单取消") && c.content.contains("挑战被人工驳回")),
        "修订单必须留取消原因：{:?}",
        order_comments
            .iter()
            .map(|c| &c.content)
            .collect::<Vec<_>>()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 驳回理由必填（无纯否决通道）：缺 reason / 纯空白 reason / 缺单据定位
/// 三负例 loud 拒绝，零副作用。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn challenge_reject_requires_nonempty_reason() {
    let dir = unique_dir("ch-reject-neg");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let (src, _order) = seed_challenge_suspended(&store, "驳回负例");

    let err = dispatch(
        &ctx,
        "challenge.reject",
        serde_json::json!({ "number": src.number }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("驳回必须携带非空 reason"), "{err}");

    let err = dispatch(
        &ctx,
        "challenge.reject",
        serde_json::json!({ "number": src.number, "reason": "   " }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("驳回必须携带非空 reason"), "{err}");

    let err = dispatch(
        &ctx,
        "challenge.reject",
        serde_json::json!({ "reason": "有理由但没有单据" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("number") && err.contains("id"), "{err}");

    // 零副作用：修订单仍活跃、源单仍 Blocked。
    assert_eq!(
        store.get_issue(src.id).unwrap().status,
        IssueStatus::Blocked
    );
    assert!(super::active_amendment_child(&store, src.id).is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

/// 驳回通道适用性负例：无挑战单（无子单）与未挂起单（子单活跃但源单
/// 非 Blocked）都诚实拒绝，不静默当普通重派。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn challenge_reject_rejects_issue_without_active_challenge() {
    let dir = unique_dir("ch-reject-misuse");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);

    // 无挑战单。
    let plain = store
        .create_issue(nemesis_board::NewIssue {
            title: "普通单".into(),
            ..Default::default()
        })
        .unwrap();
    let err = dispatch(
        &ctx,
        "challenge.reject",
        serde_json::json!({ "number": plain.number, "reason": "理由" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("没有进行中的挑战"), "{err}");

    // 子单活跃但源单非 Blocked（未挂起）：第二闸。
    let src = store
        .create_issue(nemesis_board::NewIssue {
            title: "未挂起源单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .create_issue(nemesis_board::NewIssue {
            title: "修订：未挂起".into(),
            parent_issue_id: Some(src.id),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: nemesis_board::AMENDMENT_ORIGIN_TYPE.into(),
                origin_id: src.number.clone(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    let err = dispatch(
        &ctx,
        "challenge.reject",
        serde_json::json!({ "number": src.number, "reason": "理由" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("未在挂起期"), "{err}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 非挑战 Blocked 单保持旧行为：无挑战证据（无终结链/无关闭锚）的 Blocked
/// 单手动派发仍被状态闸拒绝——挑战终局解挂不误解用户手动拉黑的单。
#[cfg(feature = "cluster")]
#[tokio::test]
async fn non_challenge_blocked_issue_dispatch_stays_rejected() {
    // 注册本地执行器：self 目标档位分臂先于五闸（core 入口单点），执行器
    // 缺席会在闸前报「本地执行器未装配」——本测试要钉的是状态闸文案，
    // 须先过路由到达闸。执行器零调用同步断言（闸拒 = 不发车）。
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let submits = shared_local_executor();

    let dir = unique_dir("ch-blocked-plain");
    let ctx = make_ctx_with_board(&dir);
    let store = store_of(&ctx);
    let src = store
        .create_issue(nemesis_board::NewIssue {
            title: "用户手动拉黑".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(src.id, IssueStatus::Blocked, &Actor::system("t"))
        .unwrap();
    let baseline = { submits.0.lock().unwrap().len() };

    let err = dispatch(
        &ctx,
        "issue.dispatch",
        serde_json::json!({ "id": src.id, "target": "self" }),
    )
    .await
    .unwrap_err();
    assert!(err.contains("不可派发"), "{err}");
    assert!(!err.contains("挑战"), "{err}");
    assert_eq!(
        store.get_issue(src.id).unwrap().status,
        IssueStatus::Blocked
    );
    {
        let calls = submits.0.lock().unwrap();
        assert_eq!(calls.len(), baseline, "闸拒不得发车");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// 人工通道两命令注册表漂移闸（system.commands 汇总发布契约）。
#[test]
fn manual_channel_commands_registered() {
    let cmds = BoardHandler.commands();
    assert!(cmds.contains(&"issue.edit_and_dispatch"));
    assert!(cmds.contains(&"challenge.reject"));
}

/// BUG-20261230-010 回归锁：dossier.export 必须经 spawn_blocking 移出 tokio
/// worker（export 是全树内容拷贝，量级无界）。本锁钉 (a) tokio::test
/// （current_thread runtime）下 spawn_blocking 路径正常完成、JoinError 传播
/// 臂不误伤；(b) number 臂契约形态（root 存在 + issues 含 NB-1）；(c) 缺
/// number 与 project_id 双参 = 诚实 Err。
#[tokio::test]
async fn test_dossier_export_spawn_blocking_contract() {
    let dir = unique_dir("dossier-export");
    let ctx = make_ctx_with_board(&dir);

    dispatch(
        &ctx,
        "issue.create",
        serde_json::json!({ "title": "档案导出锁", "priority": priority::MEDIUM }),
    )
    .await
    .expect("issue.create 应成功");

    // number 臂：root 落盘 + issues 契约（当前工作区无执行档案 = best-effort
    // 臂诚实注记，导出本身必须成功）。
    let out = dispatch(
        &ctx,
        "dossier.export",
        serde_json::json!({ "number": "NB-1" }),
    )
    .await
    .expect("dossier.export 应成功")
    .expect("应有 outcome");
    let root = out["root"].as_str().expect("root 应为字符串路径");
    assert!(
        std::path::Path::new(root).exists(),
        "导出目录必须存在: {root}"
    );
    let issues = out["issues"].as_array().expect("issues 应为数组");
    assert!(
        issues.iter().any(|v| v == "NB-1"),
        "issues 必须含 NB-1: {issues:?}"
    );

    // 缺双参 = 诚实 Err（文案不变）。
    let err = dispatch(&ctx, "dossier.export", serde_json::json!({}))
        .await
        .expect_err("缺 number 与 project_id 必须拒绝");
    assert!(err.contains("number"), "错误文案应含 number: {err}");

    let _ = std::fs::remove_dir_all(&dir);
}
