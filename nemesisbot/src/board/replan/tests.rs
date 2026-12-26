//! 重规划器编排层单测。夹具刻意不带模型（moderator_loop
//! 留空）：全部闸跳过臂 / 策略闸 / 执行链 / sweep 候选扫描不触碰 LLM 照
//! 样闭环；`run_replan_llm` 起草本体由 cluster-uat 端到端覆盖。纯逻辑层
//! （parse_replan 等）测试在 `nemesis-board/src/replan/tests.rs`。

use super::*;

use nemesis_board::replan::{PROPOSAL_COMMENT_PREFIX, ReplanAction, ReplanOp, ReplanOutput};
use nemesis_board::{Actor, CommentType, IssueStatus, NewComment, NewIssue};

// ---------- 夹具 ----------

fn replan_deps(name: &str) -> (BoardReviewDeps, std::path::PathBuf) {
    use nemesis_cluster::cluster::Cluster;
    use nemesis_cluster::types::ClusterConfig;

    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-replan-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    store.ensure_default_channels().unwrap();
    // 离线 Cluster（内存态，无 socket；不 seed worker 节点——本文件全部
    // 断言不依赖派发成功，confirm_plan 的派发失败面被其内部 catch）。
    let cluster = Arc::new(Cluster::new(ClusterConfig {
        node_id: "node-a".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: String::new(),
    }));
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    let deps = BoardReviewDeps {
        store,
        workspace,
        home: dir.clone(),
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: crate::board::review::SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };
    (deps, dir)
}

fn mk_issue(
    store: &nemesis_board::BoardStore,
    title: &str,
    parent: Option<i64>,
    creator: &Actor,
) -> nemesis_board::Issue {
    store
        .create_issue(NewIssue {
            title: title.to_string(),
            description: "重规划测试夹具".to_string(),
            priority: 2,
            creator: creator.clone(),
            parent_issue_id: parent,
            ..Default::default()
        })
        .unwrap()
}

fn write_board_config(dir: &std::path::Path, board: serde_json::Value) {
    std::fs::write(
        dir.join("config.json"),
        serde_json::json!({ "board": board }).to_string(),
    )
    .unwrap();
}

fn action(op: ReplanOp, number: &str) -> ReplanAction {
    ReplanAction {
        op: Some(op),
        number: number.to_string(),
        evidence: "NB-x 失败评论 fail_class: llm_timeout".to_string(),
        ..Default::default()
    }
}

/// 直接落 system 评论（绕开 add_comment 的 author 语义检查——测试素材）。
fn sys_comment(store: &nemesis_board::BoardStore, issue_id: i64, content: &str) {
    store
        .add_comment(NewComment {
            issue_id,
            author: Actor::system("board"),
            content: content.to_string(),
            parent_id: None,
            ctype: CommentType::System,
        })
        .unwrap();
}

// ---------- 策略闸（evaluate_policy_gates，纯函数）----------

#[test]
fn policy_gates_gate_a_rejects_add_over_budget() {
    let (deps, _dir) = replan_deps("gate-a");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child = mk_issue(&deps.store, "子单", Some(root.id), &creator);
    let children = vec![child];
    let out = ReplanOutput {
        actions: vec![action(ReplanOp::Add, ""), action(ReplanOp::Add, "")],
        ..Default::default()
    };
    let cfg = nemesis_config::BoardReplanConfig {
        max_new_subissues: 1,
        allow_cancel_active: true,
        ..Default::default()
    };
    let v = evaluate_policy_gates(&root, &children, &out, &cfg);
    assert_eq!(v.len(), 1, "只应报闸 A：{v:?}");
    assert!(v[0].contains("闸 A"), "{}", v[0]);
    assert!(v[0].contains("2 条超过上限 1"), "{}", v[0]);
}

#[test]
fn policy_gates_gate_b_requires_allow_cancel_active() {
    let (deps, _dir) = replan_deps("gate-b");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child = mk_issue(&deps.store, "在途子单", Some(root.id), &creator);
    let children = vec![child];
    let out = ReplanOutput {
        actions: vec![action(ReplanOp::Cancel, &children[0].number)],
        ..Default::default()
    };
    let cfg_off = nemesis_config::BoardReplanConfig::default();
    let v = evaluate_policy_gates(&root, &children, &out, &cfg_off);
    assert_eq!(v.len(), 1, "allow_cancel_active=false 应报闸 B：{v:?}");
    assert!(v[0].contains("闸 B"), "{}", v[0]);
    assert!(v[0].contains("allow_cancel_active=true"), "{}", v[0]);

    let cfg_on = nemesis_config::BoardReplanConfig {
        allow_cancel_active: true,
        ..Default::default()
    };
    assert!(
        evaluate_policy_gates(&root, &children, &out, &cfg_on).is_empty(),
        "显式放行后同计划应全过"
    );
}

#[test]
fn policy_gates_gate_c_rejects_out_of_tree_numbers() {
    let (deps, _dir) = replan_deps("gate-c");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child = mk_issue(&deps.store, "子单", Some(root.id), &creator);
    let children = vec![child.clone()];
    // 他树编号（合法存在于看板但不是本树直接子单）+ 不存在编号。
    let foreign = mk_issue(&deps.store, "他树子单", None, &creator);
    let out = ReplanOutput {
        actions: vec![
            action(ReplanOp::Cancel, &foreign.number),
            action(ReplanOp::Modify, "NB-999"),
        ],
        ..Default::default()
    };
    let cfg = nemesis_config::BoardReplanConfig {
        allow_cancel_active: true,
        ..Default::default()
    };
    let v = evaluate_policy_gates(&root, &children, &out, &cfg);
    assert_eq!(v.len(), 2, "两个越界编号都应报闸 C：{v:?}");
    assert!(v.iter().all(|x| x.contains("闸 C")), "{v:?}");
    assert!(v.iter().all(|x| x.contains(&root.number)), "{v:?}");
}

#[test]
fn policy_gates_terminal_cancel_is_exempt_and_clean_plan_passes() {
    let (deps, _dir) = replan_deps("gate-clean");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let done_child = mk_issue(&deps.store, "已完成子单", Some(root.id), &creator);
    deps.store
        .transition_issue(done_child.id, IssueStatus::Done, &Actor::system("board"))
        .unwrap();
    let children = vec![deps.store.get_issue(done_child.id).unwrap()];
    // 取消已终态子单 + allow_cancel_active=false：不算违反（执行时按
    // no-op 跳过）；混一个界内 modify 全过。
    let out = ReplanOutput {
        actions: vec![
            action(ReplanOp::Cancel, &children[0].number),
            ReplanAction {
                op: Some(ReplanOp::Modify),
                number: children[0].number.clone(),
                title: "新标题".to_string(),
                evidence: "e".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let cfg = nemesis_config::BoardReplanConfig::default();
    assert!(
        evaluate_policy_gates(&root, &children, &out, &cfg).is_empty(),
        "终态取消豁免 + 界内修改应全过"
    );
}

// ---------- 建议在声状态（proposal_state，去重闸 + 版本号）----------

#[test]
fn proposal_state_tracks_dedup_and_version() {
    let (deps, _dir) = replan_deps("proposal-state");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);

    let s = proposal_state(&deps.store, root.id).unwrap();
    assert!(!s.pending, "无评论 = 不在声");
    assert_eq!(s.version, 1, "首版 = 1");

    sys_comment(
        &deps.store,
        root.id,
        &format!("{PROPOSAL_COMMENT_PREFIX}计划 v1（t）"),
    );
    let s = proposal_state(&deps.store, root.id).unwrap();
    assert!(s.pending, "建议比人工评论新 = 在声待表态");
    assert_eq!(s.version, 2, "既有建议 1 条 → 下一版 = 2");

    deps.store
        .add_comment(NewComment {
            issue_id: root.id,
            author: Actor::admin("user-1"),
            content: "同意取消 NB-3".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    let s = proposal_state(&deps.store, root.id).unwrap();
    assert!(!s.pending, "人工评论在后 = 接管，去重闸放行");
    assert_eq!(s.version, 2, "人工表态不推版本");

    sys_comment(
        &deps.store,
        root.id,
        &format!("{BLOCKED_COMMENT_PREFIX}计划 v2 被拒"),
    );
    let s = proposal_state(&deps.store, root.id).unwrap();
    assert!(s.pending, "闸拒绝评论也是「重规划在声」，等人工接管");
    assert_eq!(s.version, 2, "拒绝评论不计入建议版本");
}

/// 回归锁：assisted 模式建议评论以 @提及前缀落盘
///（`@<creator> 🔁 重规划建议：…`），识别处 starts_with 直接失配 →
/// last_replan 永远 None → 去重闸对本根单终身失效（重复起草无限继续）
/// + 版本号恒 v1。修复 = 识别前剥掉一次 `@<id> ` 前缀。
#[test]
fn proposal_state_recognizes_assisted_mention_prefix() {
    let (deps, _dir) = replan_deps("proposal-mention");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);

    // assisted × admin creator 的真实落盘形态（board_replan.rs 399-412）。
    sys_comment(
        &deps.store,
        root.id,
        &format!("@{} {PROPOSAL_COMMENT_PREFIX}计划 v1（t）", creator.id),
    );
    let s = proposal_state(&deps.store, root.id).unwrap();
    assert!(
        s.pending,
        "带 @提及前缀的建议应识别为在声待表态（旧代码失配恒放行）"
    );
    assert_eq!(
        s.version, 2,
        "带前缀建议计入版本 → 下一版 = 2（旧代码恒 1）"
    );

    // 人工表态后正常接管放行。
    deps.store
        .add_comment(NewComment {
            issue_id: root.id,
            author: Actor::admin("user-1"),
            content: "同意，按建议执行".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    let s = proposal_state(&deps.store, root.id).unwrap();
    assert!(!s.pending, "人工评论在后 = 接管，去重闸放行");
    assert_eq!(s.version, 2, "人工表态不推版本");
}

/// 回归锁：in-flight 占位语义——首 claim 成功、同根单
/// 重复 claim 拒绝、不同根单互不影响、guard drop 后可再 claim。
#[test]
fn inflight_claim_blocks_concurrent_and_releases_on_drop() {
    let g = claim_replan_inflight(9_100_001).expect("首 claim 应成功");
    assert!(
        claim_replan_inflight(9_100_001).is_none(),
        "同根单在飞期间重复 claim 应拒绝"
    );
    assert!(
        claim_replan_inflight(9_100_002).is_some(),
        "不同根单互不影响"
    );
    drop(g);
    assert!(
        claim_replan_inflight(9_100_001).is_some(),
        "guard 释放后同根单可再 claim"
    );
}

// ---------- 起草闸跳过臂（draft_replan_proposal，Ok(false) 路径）----------

#[tokio::test]
async fn draft_skips_when_estop_engaged() {
    let (deps, _dir) = replan_deps("draft-estop");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    deps.estop.trigger();
    let r = draft_replan_proposal(&deps, root.id, "unknown_block_timeout")
        .await
        .expect("estop 跳过不是错误");
    assert!(!r, "estop 生效中应跳过起草");
}

#[tokio::test]
async fn draft_skips_when_replan_disabled() {
    let (deps, dir) = replan_deps("draft-disabled");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    write_board_config(&dir, serde_json::json!({ "replan": { "enabled": false } }));
    let r = draft_replan_proposal(&deps, root.id, "sweep_freeze")
        .await
        .expect("开关关是跳过不是错误");
    assert!(!r, "board.replan.enabled=false 应跳过起草");
    assert!(
        deps.store.list_comments(root.id).unwrap().is_empty(),
        "静默关 = 不落任何评论"
    );
}

#[tokio::test]
async fn draft_skips_when_config_unreadable() {
    let (deps, dir) = replan_deps("draft-config-broken");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    // home 指向不存在路径 → load_board_flags fail-closed = 关。
    let deps = BoardReviewDeps {
        home: dir.join("no-such-home"),
        ..deps
    };
    let r = draft_replan_proposal(&deps, root.id, "parent_review_fail")
        .await
        .expect("配置读取失败是跳过不是错误");
    assert!(!r, "fail-closed 读取失败应跳过起草");
}

#[tokio::test]
async fn draft_skips_when_moderator_missing() {
    let (deps, dir) = replan_deps("draft-no-moderator");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    write_board_config(
        &dir,
        serde_json::json!({ "autonomy": "autonomous", "replan": { "enabled": true } }),
    );
    let r = draft_replan_proposal(&deps, root.id, "capability_fail")
        .await
        .expect("评审引擎未就绪是跳过不是错误");
    assert!(!r, "moderator 槽空应诚实跳过（含 autonomous 模式）");
}

#[test]
fn spawn_skips_without_runtime() {
    // 无活动 tokio runtime 的同步直调（sweep_freeze_park 先例）诚实跳过，
    // 不 spawn 不 panic。
    let (deps, dir) = replan_deps("spawn-no-runtime");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    spawn_replan_draft(deps.clone(), root.id, "budget_breach");
    std::fs::remove_dir_all(&dir).ok();
}

// ---------- autonomous 执行链（autonomous_execute，LLM 无关直驱）----------

#[test]
fn execute_blocked_writes_audit_comment_and_notification() {
    let (deps, _dir) = replan_deps("exec-blocked");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child = mk_issue(&deps.store, "在途子单", Some(root.id), &creator);
    let children = vec![child.clone()];
    let out = ReplanOutput {
        actions: vec![action(ReplanOp::Cancel, &child.number)],
        ..Default::default()
    };
    let cfg = nemesis_config::BoardReplanConfig::default(); // allow_cancel_active=false
    autonomous_execute(&deps, &root, &children, &out, 1, "capability_fail", &cfg)
        .expect("闸拒绝是诚实闭环不是错误");

    // 子单不动（宁可停不可闯）。
    assert_eq!(
        deps.store.get_issue(child.id).unwrap().status,
        IssueStatus::Backlog,
        "闸拒绝后子单状态不得变化"
    );
    // 🛑 审计评论落根单。
    let comments = deps.store.list_comments(root.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.starts_with(BLOCKED_COMMENT_PREFIX)),
        "应有策略闸拒绝审计评论"
    );
    // 无差异评论（未执行不留执行差异）。
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("重规划执行差异")),
        "未执行不得落执行差异评论"
    );
    // 站内通知（创建者收件）。
    let notes = deps
        .store
        .list_notifications("admin", Some("user-1"), false, 50)
        .unwrap();
    assert!(
        notes.iter().any(
            |n| n.kind == nemesis_board::notification_kind::REPLAN_BLOCKED
                && n.issue_id == Some(root.id)
        ),
        "创建者应收到 replan_blocked 通知：{notes:?}"
    );
}

#[test]
fn execute_aborts_when_estop_engaged_mid_draft() {
    // EST-03 长跑复查回归锁：起草入口的 estop 检查到
    // autonomous_execute 之间隔着分钟级评审 LLM——发起时未生效不代表
    // 结束时仍未生效，执行入口必须复查。急停中策略闸全过的合法建议
    // 也不得产生任何自治动作（宁可停不可闯）。
    let (deps, _dir) = replan_deps("exec-estop-mid-draft");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child = mk_issue(&deps.store, "在途子单", Some(root.id), &creator);
    let children = vec![child.clone()];
    let out = ReplanOutput {
        actions: vec![action(ReplanOp::Cancel, &child.number)],
        ..Default::default()
    };
    let cfg = nemesis_config::BoardReplanConfig {
        allow_cancel_active: true,
        ..Default::default()
    };
    deps.estop.trigger(); // 模拟起草期间挂起：入口检查已过、执行未开始
    autonomous_execute(&deps, &root, &children, &out, 1, "capability_fail", &cfg)
        .expect("estop 放弃执行是诚实闭环不是错误");

    // 无任何自治动作：子单不动、无补派、无差异评论。
    assert_eq!(
        deps.store.get_issue(child.id).unwrap().status,
        IssueStatus::Backlog,
        "急停生效中子单状态不得变化"
    );
    assert_eq!(
        deps.store.list_children(root.id).unwrap().len(),
        1,
        "急停生效中不得补派新子单"
    );
    let comments = deps.store.list_comments(root.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("重规划执行差异")),
        "未执行不得落执行差异评论"
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.starts_with(BLOCKED_COMMENT_PREFIX)),
        "estop 放弃不是策略闸拒绝，不得落 🛑 停车评论"
    );
}

#[test]
fn execute_cancels_modifies_adds_and_writes_diff() {
    let (deps, _dir) = replan_deps("exec-happy");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child_a = mk_issue(&deps.store, "被替代子单", Some(root.id), &creator);
    let child_b = mk_issue(&deps.store, "待改子单", Some(root.id), &creator);
    let child_done = mk_issue(&deps.store, "已完成子单", Some(root.id), &creator);
    deps.store
        .transition_issue(child_done.id, IssueStatus::Done, &Actor::system("board"))
        .unwrap();
    let children = vec![
        child_a.clone(),
        child_b.clone(),
        deps.store.get_issue(child_done.id).unwrap(),
    ];
    let out = ReplanOutput {
        analysis: "取消替代/修标题/补缺口".to_string(),
        actions: vec![
            action(ReplanOp::Cancel, &child_a.number),
            action(ReplanOp::Cancel, &child_done.number), // 终态 → no-op 跳过
            ReplanAction {
                op: Some(ReplanOp::Modify),
                number: child_b.number.clone(),
                title: "改后的标题".to_string(),
                evidence: "e".to_string(),
                ..Default::default()
            },
            ReplanAction {
                op: Some(ReplanOp::Add),
                title: "补救子单".to_string(),
                acceptance_criteria: "- [DONE] 补上".to_string(),
                evidence: "unknown: 依赖版本未定".to_string(),
                ..Default::default()
            },
        ],
    };
    let cfg = nemesis_config::BoardReplanConfig {
        allow_cancel_active: true,
        ..Default::default()
    };
    autonomous_execute(&deps, &root, &children, &out, 2, "fail_class_freeze", &cfg)
        .expect("执行链应闭环");

    // cancel：非终态取消落 Cancelled；终态取消按 no-op 跳过保 Done。
    assert_eq!(
        deps.store.get_issue(child_a.id).unwrap().status,
        IssueStatus::Cancelled,
        "非终态子单应被取消"
    );
    assert_eq!(
        deps.store.get_issue(child_done.id).unwrap().status,
        IssueStatus::Done,
        "终态子单不得被重复取消"
    );
    // 取消证据评论落子单。
    assert!(
        deps.store
            .list_comments(child_a.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("重规划取消")),
        "被取消子单应留取消证据评论"
    );
    // modify。
    assert_eq!(
        deps.store.get_issue(child_b.id).unwrap().title,
        "改后的标题",
        "modify 应落库"
    );
    // add：confirm_plan 单一入口，新子单挂根单。
    let kids = deps.store.list_children(root.id).unwrap();
    assert_eq!(
        kids.len(),
        4,
        "根单下应有 3 旧 + 1 新子单（新增经 confirm_plan 落库）：{:?}",
        kids.iter().map(|k| &k.title).collect::<Vec<_>>()
    );
    assert!(
        kids.iter().any(|k| k.title == "补救子单"),
        "新增子单应带建议标题"
    );
    // 差异评论逐段诚实记账。
    let diff = deps
        .store
        .list_comments(root.id)
        .unwrap()
        .into_iter()
        .find(|c| c.content.contains("重规划执行差异"))
        .expect("应落执行差异评论");
    assert!(
        diff.content
            .contains(&format!("- 取消：{}", child_a.number))
    );
    assert!(
        diff.content
            .contains(&format!("- 修改：{}", child_b.number))
    );
    assert!(diff.content.contains("- 新增子单：1 条"));
    assert!(
        diff.content
            .contains(&format!("{}（已终态", child_done.number)),
        "终态取消应记入跳过段：{}",
        diff.content
    );
}

/// 回归锁（BUG-20261225-023）：同一计划内对同一子单的重复 cancel/modify
/// 动作按子单幂等——取消通知评论恰 1 条、差异评论不出现自相矛盾的
/// 「取消落状态失败」、修改段不重复列同一编号。
#[test]
fn execute_duplicate_actions_on_same_child_are_idempotent() {
    let (deps, _dir) = replan_deps("exec-dup-actions");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child_a = mk_issue(&deps.store, "被取消子单", Some(root.id), &creator);
    let child_b = mk_issue(&deps.store, "被改子单", Some(root.id), &creator);
    let children = vec![child_a.clone(), child_b.clone()];
    let out = ReplanOutput {
        actions: vec![
            action(ReplanOp::Cancel, &child_a.number),
            action(ReplanOp::Cancel, &child_a.number),
            ReplanAction {
                op: Some(ReplanOp::Modify),
                number: child_b.number.clone(),
                title: "改后的标题".to_string(),
                evidence: "e".to_string(),
                ..Default::default()
            },
            ReplanAction {
                op: Some(ReplanOp::Modify),
                number: child_b.number.clone(),
                description: "补充说明".to_string(),
                evidence: "e".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let cfg = nemesis_config::BoardReplanConfig {
        allow_cancel_active: true,
        ..Default::default()
    };
    autonomous_execute(&deps, &root, &children, &out, 1, "capability_fail", &cfg)
        .expect("执行链应闭环");

    assert_eq!(
        deps.store.get_issue(child_a.id).unwrap().status,
        IssueStatus::Cancelled,
        "子单应被取消"
    );
    let child_a_comments = deps.store.list_comments(child_a.id).unwrap();
    let notices: Vec<&str> = child_a_comments
        .iter()
        .filter(|c| c.content.contains("重规划取消"))
        .map(|c| c.content.as_str())
        .collect();
    assert_eq!(
        notices.len(),
        1,
        "同一子单的取消通知评论应恰 1 条：{notices:?}"
    );
    // 通知评论恒为事实：接在状态机自带的 status_change 评论之后（转移
    // 成功才落盘）。
    let status_idx = child_a_comments
        .iter()
        .position(|c| c.ctype == CommentType::StatusChange && c.content.ends_with("cancelled"))
        .expect("取消应留 status_change 评论");
    let notice_idx = child_a_comments
        .iter()
        .position(|c| c.content.contains("重规划取消"))
        .expect("应留取消通知评论");
    assert!(
        notice_idx > status_idx,
        "取消通知评论应在 status_change 之后（转移成功才落盘）：{:?}",
        child_a_comments
            .iter()
            .map(|c| c.content.as_str())
            .collect::<Vec<_>>()
    );
    // 重复 modify 各自字段都落库（合并语义），不被去重吞掉。
    let live_b = deps.store.get_issue(child_b.id).unwrap();
    assert_eq!(live_b.title, "改后的标题");
    assert_eq!(live_b.description, "补充说明");
    let diff = deps
        .store
        .list_comments(root.id)
        .unwrap()
        .into_iter()
        .find(|c| c.content.contains("重规划执行差异"))
        .expect("应落执行差异评论");
    assert!(
        !diff.content.contains("取消落状态失败"),
        "重复 cancel 不得记成取消失败（差异评论自相矛盾）：{}",
        diff.content
    );
    assert_eq!(
        diff.content.matches("- 修改：").count(),
        1,
        "修改段应恰 1 行：{}",
        diff.content
    );
    assert!(
        !diff
            .content
            .contains(&format!("{}、{}", child_b.number, child_b.number)),
        "修改段不应重复列同一编号：{}",
        diff.content
    );
}

/// 回归锁（BUG-20261225-023）：`children` 是起草前快照——起草窗口内子单
/// 已落终态（交付完成）时，执行臂按库内现态判终态：不落取消通知评论、
/// 按「已终态」跳过记账（提示词纪律 1「已 done 的子单一律不触碰」）。
#[test]
fn execute_cancel_reads_live_status_not_stale_snapshot() {
    let (deps, _dir) = replan_deps("exec-stale-snapshot");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child = mk_issue(&deps.store, "起草时在途子单", Some(root.id), &creator);
    let children = vec![child.clone()]; // 起草前快照：Backlog
    // 模拟起草窗口（分钟级 LLM）内子单交付完成。
    deps.store
        .transition_issue(child.id, IssueStatus::Done, &Actor::system("board"))
        .unwrap();
    let out = ReplanOutput {
        actions: vec![action(ReplanOp::Cancel, &child.number)],
        ..Default::default()
    };
    let cfg = nemesis_config::BoardReplanConfig {
        allow_cancel_active: true,
        ..Default::default()
    };
    autonomous_execute(&deps, &root, &children, &out, 1, "capability_fail", &cfg)
        .expect("执行链应闭环");

    assert_eq!(
        deps.store.get_issue(child.id).unwrap().status,
        IssueStatus::Done,
        "已 done 子单不得被取消"
    );
    let child_comments = deps.store.list_comments(child.id).unwrap();
    let notices: Vec<&str> = child_comments
        .iter()
        .filter(|c| c.content.contains("重规划取消"))
        .map(|c| c.content.as_str())
        .collect();
    assert!(
        notices.is_empty(),
        "已终态子单不得留「重规划取消」通知评论（未取消却声称取消）：{notices:?}"
    );
    let diff = deps
        .store
        .list_comments(root.id)
        .unwrap()
        .into_iter()
        .find(|c| c.content.contains("重规划执行差异"))
        .expect("应落执行差异评论");
    assert!(
        diff.content
            .contains(&format!("{}（已终态 done）", child.number)),
        "快照过期应按已终态跳过记账：{}",
        diff.content
    );
    assert!(
        !diff.content.contains("取消落状态失败"),
        "预期内的终态跳过不得记成失败：{}",
        diff.content
    );
}

/// 回归锁（BUG-20261225-023）：策略闸同样吃起草前快照——起草窗口内
/// 子单已交付完成时，缺省配置（allow_cancel_active=false）下取消动作
/// 按现态终态豁免，不得把整份计划（含合法的 add）拦成 🛑 停车。
#[test]
fn execute_gate_b_reads_live_status_not_stale_snapshot() {
    let (deps, _dir) = replan_deps("exec-gate-stale-snapshot");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child = mk_issue(&deps.store, "起草时在途子单", Some(root.id), &creator);
    deps.store
        .transition_issue(child.id, IssueStatus::InProgress, &Actor::system("board"))
        .unwrap();
    let children = vec![deps.store.get_issue(child.id).unwrap()]; // 快照：in_progress
    // 模拟起草窗口（分钟级 LLM）内子单交付完成。
    deps.store
        .transition_issue(child.id, IssueStatus::Done, &Actor::system("board"))
        .unwrap();
    let out = ReplanOutput {
        actions: vec![
            action(ReplanOp::Cancel, &child.number),
            ReplanAction {
                op: Some(ReplanOp::Add),
                title: "补救子单".to_string(),
                acceptance_criteria: "- [DONE] 补上".to_string(),
                evidence: "unknown: 依赖版本未定".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    // 缺省配置：allow_cancel_active=false。
    let cfg = nemesis_config::BoardReplanConfig::default();
    autonomous_execute(&deps, &root, &children, &out, 1, "sweep_freeze", &cfg)
        .expect("执行链应闭环");

    // 不落 🛑 停车评论；合法 add 照常执行。
    let comments = deps.store.list_comments(root.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.starts_with(BLOCKED_COMMENT_PREFIX)),
        "已终态子单的取消应按闸 B 终态豁免，不得拦停整份计划：{:?}",
        comments
            .iter()
            .map(|c| c.content.as_str())
            .collect::<Vec<_>>()
    );
    let kids = deps.store.list_children(root.id).unwrap();
    assert!(
        kids.iter().any(|k| k.title == "补救子单"),
        "快照过期误判不得吞掉合法新增动作：{:?}",
        kids.iter().map(|k| &k.title).collect::<Vec<_>>()
    );
    let diff = comments
        .iter()
        .find(|c| c.content.contains("重规划执行差异"))
        .expect("应落执行差异评论");
    assert!(
        diff.content
            .contains(&format!("{}（已终态 done）", child.number)),
        "取消应按已终态跳过记账：{}",
        diff.content
    );
}

/// 回归锁（BUG-20261225-023）：modify 同样按现态不触碰终态子单（提示词
/// 纪律 1「已 done 的子单一律不触碰」的执行体兜底——`update_issue` 自身
/// 无终态闸）：起草窗口内已交付完成的子单，标题/验收标准不被自治重规划
/// 改写，差异评论按「已终态」跳过记账。
#[test]
fn execute_modify_skips_terminal_child() {
    let (deps, _dir) = replan_deps("exec-modify-terminal");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child = mk_issue(&deps.store, "在途子单", Some(root.id), &creator);
    deps.store
        .transition_issue(child.id, IssueStatus::InProgress, &Actor::system("board"))
        .unwrap();
    let children = vec![deps.store.get_issue(child.id).unwrap()]; // 快照：in_progress
    // 模拟起草窗口（分钟级 LLM）内子单交付完成。
    deps.store
        .transition_issue(child.id, IssueStatus::Done, &Actor::system("board"))
        .unwrap();
    let out = ReplanOutput {
        actions: vec![ReplanAction {
            op: Some(ReplanOp::Modify),
            number: child.number.clone(),
            title: "被改写的标题".to_string(),
            acceptance_criteria: "- [DONE] 事后追加的标准".to_string(),
            evidence: "e".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let cfg = nemesis_config::BoardReplanConfig::default();
    autonomous_execute(&deps, &root, &children, &out, 1, "sweep_freeze", &cfg)
        .expect("执行链应闭环");

    let live = deps.store.get_issue(child.id).unwrap();
    assert_eq!(
        live.title, "在途子单",
        "已 done 子单标题不得被自治重规划改写"
    );
    assert_ne!(
        live.acceptance_criteria.as_deref(),
        Some("- [DONE] 事后追加的标准"),
        "已 done 子单验收标准不得被自治重规划改写"
    );
    let diff = deps
        .store
        .list_comments(root.id)
        .unwrap()
        .into_iter()
        .find(|c| c.content.contains("重规划执行差异"))
        .expect("应落执行差异评论");
    assert!(
        diff.content
            .contains(&format!("{}（已终态 done，不修改）", child.number)),
        "终态子单的修改应按已终态跳过记账：{}",
        diff.content
    );
    assert!(
        !diff.content.contains("- 修改："),
        "终态子单不得计入修改段：{}",
        diff.content
    );
}

/// 回归锁（BUG-20261225-023）：根单同样是起草前快照——起草窗口内根单已
/// 落终态（人工取消 / 验收通过）时计划前提失效：不取消子单、不新增发车，
/// 差异评论诚实记「根单已终态，计划未执行」。
#[test]
fn execute_skips_when_root_settled_after_snapshot() {
    for (name, status) in [
        ("cancelled", IssueStatus::Cancelled),
        ("done", IssueStatus::Done),
    ] {
        let (deps, _dir) = replan_deps(&format!("exec-root-terminal-{name}"));
        let creator = Actor::admin("user-1");
        let root = mk_issue(&deps.store, "根单", None, &creator);
        let child = mk_issue(&deps.store, "在途子单", Some(root.id), &creator);
        let children = vec![child.clone()];
        // 模拟起草窗口（分钟级 LLM）内根单落终态。
        deps.store
            .transition_issue(root.id, status, &Actor::system("board"))
            .unwrap();
        let out = ReplanOutput {
            actions: vec![
                action(ReplanOp::Cancel, &child.number),
                ReplanAction {
                    op: Some(ReplanOp::Add),
                    title: "补救子单".to_string(),
                    acceptance_criteria: "- [DONE] 补上".to_string(),
                    evidence: "unknown: 依赖版本未定".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let cfg = nemesis_config::BoardReplanConfig {
            allow_cancel_active: true,
            ..Default::default()
        };
        autonomous_execute(&deps, &root, &children, &out, 1, "sweep_freeze", &cfg)
            .expect("执行链应闭环");

        assert_eq!(
            deps.store.get_issue(child.id).unwrap().status,
            IssueStatus::Backlog,
            "根单已终态（{name}）时不得取消子单"
        );
        assert!(
            !deps
                .store
                .list_comments(child.id)
                .unwrap()
                .iter()
                .any(|c| c.content.contains("重规划取消")),
            "根单已终态（{name}）时子单不得留取消通知评论"
        );
        let kids = deps.store.list_children(root.id).unwrap();
        assert_eq!(
            kids.len(),
            1,
            "根单已终态（{name}）时不得新增子单：{:?}",
            kids.iter().map(|k| &k.title).collect::<Vec<_>>()
        );
        let comments = deps.store.list_comments(root.id).unwrap();
        let diff = comments
            .iter()
            .find(|c| c.content.contains("重规划执行差异"))
            .expect("应落执行差异评论");
        assert!(
            diff.content
                .contains(&format!("根单已终态 {name}（起草期间落定），计划未执行")),
            "差异评论应诚实记根单已终态未执行：{}",
            diff.content
        );
        assert!(
            !diff.content.contains("- 取消：") && !diff.content.contains("- 新增子单"),
            "根单已终态时差异评论不得声称已取消/已新增：{}",
            diff.content
        );
    }
}

/// 回归锁（BUG-20261225-023）：起草窗口内子单已移出本单（改挂他树）时，
/// 作用域按现态收窄——闸 C 按「不在直接子单集合（他树）」拒绝整份计划
/// （宁可停不可闯），不对已移出的子单执行取消。
#[test]
fn execute_scope_shrinks_for_child_moved_out_after_snapshot() {
    let (deps, _dir) = replan_deps("exec-child-moved-out");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let other_root = mk_issue(&deps.store, "他树根单", None, &creator);
    let child = mk_issue(&deps.store, "被移出的子单", Some(root.id), &creator);
    let children = vec![child.clone()];
    // 模拟起草窗口内子单改挂他树。
    deps.store
        .update_issue(
            child.id,
            &nemesis_board::IssuePatch {
                parent_issue_id: Some(other_root.id),
                ..Default::default()
            },
            &Actor::system("board"),
        )
        .unwrap();
    let out = ReplanOutput {
        actions: vec![action(ReplanOp::Cancel, &child.number)],
        ..Default::default()
    };
    let cfg = nemesis_config::BoardReplanConfig {
        allow_cancel_active: true,
        ..Default::default()
    };
    autonomous_execute(&deps, &root, &children, &out, 1, "sweep_freeze", &cfg)
        .expect("执行链应闭环");

    assert_eq!(
        deps.store.get_issue(child.id).unwrap().status,
        IssueStatus::Backlog,
        "已移出本单的子单不得被取消"
    );
    assert!(
        !deps
            .store
            .list_comments(child.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("重规划取消")),
        "已移出本单的子单不得留取消通知评论"
    );
    let comments = deps.store.list_comments(root.id).unwrap();
    let blocked = comments
        .iter()
        .find(|c| c.content.starts_with(BLOCKED_COMMENT_PREFIX))
        .expect("移出本单的子单应按闸 C 拒绝（作用域按现态收窄）");
    assert!(
        blocked.content.contains("闸 C") && blocked.content.contains(&child.number),
        "拦截评论应指明闸 C 与涉事编号：{}",
        blocked.content
    );
}

// ---------- 触发点④ 候选扫描（sweep_unknown_block_candidates）----------

/// 在指定子单上落一条未裁决 unknown 批评论（system + `unknown: ` 行）。
fn plant_unknown(store: &nemesis_board::BoardStore, issue_id: i64, item: &str) -> i64 {
    sys_comment(store, issue_id, &format!("unknown: {item}\n"));
    store
        .list_comments(issue_id)
        .unwrap()
        .into_iter()
        .find(|c| c.content.trim_start().starts_with("unknown:"))
        .unwrap()
        .id
}

#[test]
fn sweep_candidates_respect_timeout_estop_and_state() {
    let (deps, dir) = replan_deps("sweep-matrix");
    let creator = Actor::admin("user-1");
    let db = dir.join("board.db");

    // aged：全终态子树 + 未裁决 unknown（回龄 7200s）→ 候选。
    let aged_root = mk_issue(&deps.store, "aged", None, &creator);
    let aged_child = mk_issue(&deps.store, "aged 子", Some(aged_root.id), &creator);
    deps.store
        .transition_issue(aged_child.id, IssueStatus::Done, &Actor::system("board"))
        .unwrap();
    let unknown_id = plant_unknown(&deps.store, aged_child.id, "依赖服务版本未定");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE comment SET created_at = ?1 WHERE id = ?2",
            rusqlite::params![now - 7200, unknown_id],
        )
        .unwrap();
    }

    // fresh：同形态但 unknown 是刚落的（age≈0 < timeout）→ 不候选。
    let fresh_root = mk_issue(&deps.store, "fresh", None, &creator);
    let fresh_child = mk_issue(&deps.store, "fresh 子", Some(fresh_root.id), &creator);
    deps.store
        .transition_issue(
            fresh_child.id,
            IssueStatus::Cancelled,
            &Actor::system("board"),
        )
        .unwrap();
    plant_unknown(&deps.store, fresh_child.id, "刚发现的 unknown");

    // inflight：子单非终态（有事件链兜底）→ 不候选。
    let inflight_root = mk_issue(&deps.store, "inflight", None, &creator);
    mk_issue(&deps.store, "在途子", Some(inflight_root.id), &creator);

    // nounknown：全终态但无 unknown 批 → 不候选。
    let clean_root = mk_issue(&deps.store, "clean", None, &creator);
    let clean_child = mk_issue(&deps.store, "clean 子", Some(clean_root.id), &creator);
    deps.store
        .transition_issue(clean_child.id, IssueStatus::Done, &Actor::system("board"))
        .unwrap();

    let candidates = sweep_unknown_block_candidates(&deps, 3600);
    assert_eq!(
        candidates,
        vec![aged_root.id],
        "只有 aged 形态应入选：{candidates:?}"
    );

    // timeout=0 恒空；estop 生效恒空。
    assert!(sweep_unknown_block_candidates(&deps, 0).is_empty(), "0=关");
    deps.estop.trigger();
    assert!(
        sweep_unknown_block_candidates(&deps, 3600).is_empty(),
        "estop 生效中不扫描"
    );
}

// ---------- 证据材料组装（build_replan_user_prompt）----------

#[test]
fn prompt_carries_evidence_materials() {
    let (deps, _dir) = replan_deps("prompt");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根任务", None, &creator);
    deps.store
        .update_issue(
            root.id,
            &nemesis_board::IssuePatch {
                acceptance_criteria: Some("[TOUCH] src/a.rs\n[CHECK] re: 交付验收".to_string()),
                ..Default::default()
            },
            &Actor::admin("user-1"),
        )
        .unwrap();
    let child_a = mk_issue(&deps.store, "失败子单", Some(root.id), &creator);
    let child_b = mk_issue(&deps.store, "冲突子单", Some(root.id), &creator);
    for cid in [child_a.id, child_b.id] {
        deps.store
            .update_issue(
                cid,
                &nemesis_board::IssuePatch {
                    acceptance_criteria: Some("[TOUCH] src/a.rs".to_string()),
                    ..Default::default()
                },
                &Actor::admin("user-1"),
            )
            .unwrap();
    }
    sys_comment(
        &deps.store,
        child_a.id,
        "⛔ 任务失败：超时\nfail_class: llm_timeout",
    );
    sys_comment(
        &deps.store,
        child_a.id,
        "评审结论：FAIL\n## 差距\n- 缺少错误分支处理",
    );
    // 从 store 重取（mk_issue 返回的是 update 前的旧结构体，ac 需要新值）。
    let children = vec![
        deps.store.get_issue(child_a.id).unwrap(),
        deps.store.get_issue(child_b.id).unwrap(),
    ];

    let p = build_replan_user_prompt(
        &deps.store.get_issue(root.id).unwrap(),
        &children,
        &deps.store,
        "sweep_freeze（触发单 NB-2）",
        None,
    );
    assert!(p.contains("触发源：sweep_freeze（触发单 NB-2）"), "{p}");
    assert!(p.contains("## 根任务背景"));
    assert!(p.contains("## 子单现状"));
    assert!(
        p.contains("最近失败分类：llm_timeout"),
        "fail_class 行应进材料"
    );
    assert!(p.contains("缺少错误分支处理"), "差距段应取「## 差距」尾段");
    assert!(p.contains("[TOUCH] 声明：src/a.rs"), "[TOUCH] 声明应进材料");
    assert!(
        p.contains("[TOUCH] 资源冲突") && p.contains("src/a.rs："),
        "跨单重复声明应进冲突段：{p}"
    );
}

// ---------- 空 / 无改动执行面 ----------

#[test]
fn execute_empty_plan_writes_honest_noop_diff() {
    let (deps, _dir) = replan_deps("exec-empty");
    let creator = Actor::admin("user-1");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let child = mk_issue(&deps.store, "子单", Some(root.id), &creator);
    let children = vec![child.clone()];
    let out = ReplanOutput::default(); // 无建议动作
    let cfg = nemesis_config::BoardReplanConfig::default();
    autonomous_execute(&deps, &root, &children, &out, 3, "parent_review_fail", &cfg)
        .expect("空计划执行应闭环");
    let diff = deps
        .store
        .list_comments(root.id)
        .unwrap()
        .into_iter()
        .find(|c| c.content.contains("重规划执行差异"))
        .expect("空计划也应落差异评论（诚实记账）");
    assert!(diff.content.contains("无实际改动"), "{}", diff.content);
    assert_eq!(
        deps.store.get_issue(child.id).unwrap().status,
        IssueStatus::Backlog,
        "空计划不得改动子单"
    );
}

// ---------- 判据编写链执行根适配（BUG 2026-12-07 批次二）----------

/// 项目单的重规划 user prompt 注入执行根事实段——replan 改判据时不再
/// 复刻「项目根目录」错误世界观（计算器4 23 轮死结直接成因之一）。
#[test]
fn replan_user_prompt_injects_exec_root_note_for_project_issue() {
    let (deps, dir) = replan_deps("replan_exec_root_inject");
    let creator = Actor::system("board");
    let project = deps
        .store
        .create_project(
            "判据错位项目",
            "测试",
            None,
            "🏗️",
            "",
            Some(r"C:\proj\计算器4"),
            Some(false),
            "project-dev",
        )
        .expect("create project");
    let root = deps
        .store
        .create_issue(NewIssue {
            title: "根单".to_string(),
            description: "重规划测试夹具".to_string(),
            priority: 2,
            creator: creator.clone(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let prompt = build_replan_user_prompt(&root, &[], &deps.store, "评审连续 FAIL", None);
    assert!(
        prompt.contains("# 项目目录与执行根"),
        "项目单重规划 prompt 必须含执行根段: {prompt}"
    );
    assert!(
        prompt.contains(r"C:\proj\计算器4"),
        "项目目录路径必须在场: {prompt}"
    );
    assert!(
        prompt.contains("file:code/"),
        "锚点形态纪律必须在场——replan 改 AC 统一 file:code/... 形态"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 非项目单 = 零注入字节（prompt 不出现执行根段，形态与历史一致）。
#[test]
fn replan_user_prompt_no_exec_root_note_for_non_project_issue() {
    let (deps, dir) = replan_deps("replan_exec_root_none");
    let creator = Actor::system("board");
    let root = mk_issue(&deps.store, "根单", None, &creator);
    let prompt = build_replan_user_prompt(&root, &[], &deps.store, "评审连续 FAIL", None);
    assert!(
        !prompt.contains("执行根"),
        "非项目单不得出现执行根段: {prompt}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
