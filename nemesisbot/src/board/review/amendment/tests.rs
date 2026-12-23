//! 修订单评审与生效面测试（挑战回路批 3）。全程无 LLM：受理建单全链 +
//! LLM 前置臂（坏块计轮重派 / 预算耗尽停车 / 交付缺席廉价拒 / 无活跃链
//! fail-closed 停车 / loop 未就绪交人工兜底）。LLM 三态判定（PASS 生效 /
//! FAIL 拒因 / UNSURE 停车）与复现否证臂归批 8 UAT（真模型驱动）。

use nemesis_board::models::dispatch_state;
use nemesis_board::{CommentType, IssueStatus, NewComment, NewIssue};

use super::*;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn source_issue(store: &nemesis_board::BoardStore, name: &str) -> nemesis_board::Issue {
    let reviewer = nemesis_board::Actor::agent("node-a");
    let issue = store
        .create_issue(NewIssue {
            title: name.to_string(),
            acceptance_criteria: Some("[CHECK] re:验收完成标志XYZ".to_string()),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    issue
}

/// 建修订单形态：origin=AMENDMENT + parent=源单 + 两跳 InReview + 可选
/// 交付评论（worker 侧 Delivery）。
fn amendment_order_in_review(
    store: &nemesis_board::BoardStore,
    source: &nemesis_board::Issue,
    delivery: Option<&str>,
) -> nemesis_board::Issue {
    let reviewer = nemesis_board::Actor::agent("node-a");
    let order = store
        .create_issue(NewIssue {
            title: format!("修订：{}（R1）", source.number),
            description: "修订事实面（受理模板）".to_string(),
            priority: source.priority,
            acceptance_criteria: Some("修订包三件套 + 复现记录".to_string()),
            parent_issue_id: Some(source.id),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: nemesis_board::AMENDMENT_ORIGIN_TYPE.into(),
                origin_id: source.number.clone(),
                origin_meta: Default::default(),
            }),
            required_profession: Some("architecture".to_string()),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    // 钉集群档（趁 backlog 窗口；受理建单臂对显式集群档源单做同款继承）——
    // 否则重派臂以默认本地档指名 node-b 会被档位前置闸 loud 拒绝。
    store
        .set_issue_execution(
            order.id,
            Some(nemesis_board::ExecutionTier::Cluster),
            &reviewer,
        )
        .unwrap();
    store
        .transition_issue(order.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    store
        .transition_issue(order.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    if let Some(text) = delivery {
        store
            .add_comment(NewComment {
                issue_id: order.id,
                author: nemesis_board::Actor::agent("node-b"),
                content: text.to_string(),
                parent_id: None,
                ctype: CommentType::Delivery,
            })
            .unwrap();
    }
    order
}

/// 挂一条已完结历史派发（worker=node-b；活跃派发会被重复派发闸拒绝）。
fn seed_done_dispatch(store: &nemesis_board::BoardStore, issue_id: i64, tag: &str) {
    store
        .insert_dispatch(
            tag,
            issue_id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    store.finish_dispatch(tag, dispatch_state::DONE).unwrap();
}

// ---------------------------------------------------------------------------
// 受理建单全链（无 LLM）
// ---------------------------------------------------------------------------

#[test]
fn accept_creates_order_suspends_source_and_opens_chain() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-accept");
    let store = deps.store.as_ref();
    let source = source_issue(store, "受理挂起单");
    let block = nemesis_board::ChallengeBlock {
        challenge_type: nemesis_board::ChallengeType::RequirementConflict,
        constraints: vec![nemesis_board::ChallengeConstraint {
            source: "file:docs/prd.md".into(),
            text_hash: "deadbeef".into(),
            evidence: "探针输出 InvokePattern=0".into(),
        }],
        proposal: "拆放开 UIA 冻结的前置子单".into(),
    };

    let order_number =
        accept_and_create_amendment_order(&deps, &source, &block).expect("受理建单必须成功");

    // 订单形态：标题点名源单 + origin/parent/专业定向。
    let order = store.get_issue_by_number(&order_number).unwrap();
    assert!(order.title.starts_with("修订："), "{}", order.title);
    assert!(order.title.contains(&source.number), "{}", order.title);
    assert!(is_amendment_order(&order));
    assert_eq!(order.parent_issue_id, Some(source.id));
    assert_eq!(order.required_profession.as_deref(), Some("architecture"));

    // 源单挂起：Blocked + 受理挂起/处理中两条 ⏸ 评论。
    assert_eq!(
        store.get_issue(source.id).unwrap().status,
        IssueStatus::Blocked
    );
    let comments = store.list_comments(source.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("挑战受理挂起")),
        "{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(comments.iter().any(|c| c.content.contains("挑战处理中")));

    // 链账本：active seq=1 且 order 对上；约束源随受理入账（物种二判定
    // 比对键，批 5）。
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    let chain = ledger.active_chain_for(source.id).expect("受理必须开链");
    assert_eq!(chain.seq, 1);
    assert_eq!(chain.order_issue_id, order.id);
    assert_eq!(chain.rounds, 0);
    assert_eq!(
        chain.constraint_sources,
        vec!["file:docs/prd.md".to_string()],
        "受理必须把挑战书约束源写进链记录"
    );

    // 派发闸联动：Blocked + 活跃修订单 = 挑战处理中专属文案（自动恢复语义）。
    let err = nemesis_workflow_core::gates::dispatch_gates(store, source.id).unwrap_err();
    assert!(err.contains("挑战处理中"), "{err}");
    assert!(err.contains("自动恢复"), "{err}");

    let _ = std::fs::remove_dir_all(&deps.home);
}

#[test]
fn accept_second_chain_increments_seq() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-accept-seq");
    let store = deps.store.as_ref();
    let source = source_issue(store, "二链单");
    let block = nemesis_board::ChallengeBlock {
        challenge_type: nemesis_board::ChallengeType::RequirementConflict,
        constraints: Vec::new(),
        proposal: "方向一".into(),
    };
    let first = accept_and_create_amendment_order(&deps, &source, &block).unwrap();
    // 第一条链收口（模拟修订生效后的 settled），再受理 = seq 递增。
    // 恢复模拟走产品同款状态机路径（restore_source_and_redispatch：
    // blocked→todo→派发 in_progress；blocked→in_review 非法）。
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.close_chain(source.id, "settled");
    let t = nemesis_board::Actor::system("t");
    store
        .transition_issue(source.id, IssueStatus::Todo, &t)
        .unwrap();
    store
        .transition_issue(source.id, IssueStatus::InProgress, &t)
        .unwrap();
    store
        .transition_issue(source.id, IssueStatus::InReview, &t)
        .unwrap();
    let block2 = nemesis_board::ChallengeBlock {
        proposal: "方向二".into(),
        ..block
    };
    let second = accept_and_create_amendment_order(&deps, &source, &block2).unwrap();
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    let chains = ledger.chains_for(source.id);
    assert_eq!(chains.len(), 2);
    assert_eq!(chains[0].seq, 1);
    assert_eq!(chains[0].state, "settled");
    assert_eq!(chains[1].seq, 2);
    assert_eq!(chains[1].state, "active");
    let order2 = store.get_issue_by_number(&second).unwrap();
    assert_eq!(chains[1].order_issue_id, order2.id);
    assert!(order2.title.contains("R2"), "{}", order2.title);
    assert_ne!(first, second);
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------------------------------------------------------------------------
// 恢复重派预算闸（BUG-20261219-003）：源单漏斗重派预算耗尽后，修订单
// 否证/生效臂的自动恢复重派被拦下（源单保持挂起等人，防耗尽后第 N+1 派
// 重入决策表终局把 blocked 停车终态冲成级联中继态）。
// ---------------------------------------------------------------------------

#[test]
fn restore_withholds_when_source_redispatch_budget_exhausted() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-restore-withhold");
    let store = deps.store.as_ref();
    let source = source_issue(store, "恢复预算闸单");
    let block = nemesis_board::ChallengeBlock {
        challenge_type: nemesis_board::ChallengeType::RequirementConflict,
        constraints: Vec::new(),
        proposal: "方向".into(),
    };
    let order_number =
        accept_and_create_amendment_order(&deps, &source, &block).expect("受理建单必须成功");
    let order = store.get_issue_by_number(&order_number).unwrap();
    // 耗尽现场：首派 + ❌重派×2（max_redispatch 缺省 2 → round = 3−1 已耗尽）。
    seed_done_dispatch(store, source.id, "task-rw-1");
    seed_done_dispatch(store, source.id, "task-rw-2");
    seed_done_dispatch(store, source.id, "task-rw-3");

    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    let restored = super::restore_source_and_redispatch(
        &deps,
        &mut ledger,
        &source,
        &order,
        1,
        false,
        "test-node",
    )
    .expect("预算闸拦下是诚实返回不是 Err");
    assert!(!restored, "预算耗尽后恢复重派必须被拦下");
    // 源单保持挂起（Blocked），不派第 4 次。
    assert_eq!(
        store.get_issue(source.id).unwrap().status,
        IssueStatus::Blocked
    );
    assert_eq!(store.list_dispatches(source.id).unwrap().len(), 3);
    // 链照常 settled（修订/否证事实已成立，只拦「派」这个动作）。
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    let chains = ledger.chains_for(source.id);
    assert_eq!(chains.len(), 1);
    assert_eq!(chains[0].state, "settled");
    // 诚实评论留痕（事实 + 人工通道指引）。
    let comments = store.list_comments(source.id).unwrap();
    let note = comments
        .iter()
        .find(|c| c.content.contains("恢复重派被预算闸拦下"))
        .expect("必须有预算闸拦下评论");
    assert!(note.content.contains("issue.dispatch"), "{}", note.content);
    assert!(
        !note.content.contains("review.retrigger"),
        "BUG-20261219-005：retrigger 在本现场是死路（order Done/source Blocked，仅 in_review 可重触发），不得进人工通道指引"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[test]
fn restore_dispatches_when_redispatch_budget_remaining() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-restore-dispatch");
    let store = deps.store.as_ref();
    let source = source_issue(store, "恢复派发单");
    let block = nemesis_board::ChallengeBlock {
        challenge_type: nemesis_board::ChallengeType::RequirementConflict,
        constraints: Vec::new(),
        proposal: "方向".into(),
    };
    let order_number =
        accept_and_create_amendment_order(&deps, &source, &block).expect("受理建单必须成功");
    let order = store.get_issue_by_number(&order_number).unwrap();
    // 预算未耗尽现场：仅首派（round = 1−1 = 0 < 2），worker=self 走本地档。
    store
        .insert_dispatch(
            "task-rd-1",
            source.id,
            "self",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    store
        .finish_dispatch("task-rd-1", dispatch_state::DONE)
        .unwrap();

    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    let restored = super::restore_source_and_redispatch(
        &deps,
        &mut ledger,
        &source,
        &order,
        1,
        true,
        "test-node",
    )
    .expect("预算未耗尽必须照常恢复重派");
    assert!(restored);
    // Blocked→Todo→派发：in_progress + 派发行 +1。
    assert_eq!(
        store.get_issue(source.id).unwrap().status,
        IssueStatus::InProgress
    );
    assert_eq!(store.list_dispatches(source.id).unwrap().len(), 2);
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    assert_eq!(ledger.chains_for(source.id)[0].state, "settled");
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[tokio::test]
async fn recovery_budget_exhausted_without_loop_pends_selfheal_keeps_blocked() {
    let (deps, _ws) = crate::board::review::tests::review_deps("am-recovery-selfheal");
    let store = deps.store.as_ref();
    let source = source_issue(store, "恢复收口单");
    let block = nemesis_board::ChallengeBlock {
        challenge_type: nemesis_board::ChallengeType::RequirementConflict,
        constraints: Vec::new(),
        proposal: "方向".into(),
    };
    let order_number =
        accept_and_create_amendment_order(&deps, &source, &block).expect("受理建单必须成功");
    let order = store.get_issue_by_number(&order_number).unwrap();
    seed_done_dispatch(store, source.id, "task-rc-1");
    seed_done_dispatch(store, source.id, "task-rc-2");
    seed_done_dispatch(store, source.id, "task-rc-3");

    // 无 agent_loop 环境（单测夹具）：裁决梯子落 PendingSelfheal（S 类
    // 挂起，等自动重入）——源单保持挂起、无新派发、不落 🎩 停车牌。
    super::amendment_recovery_budget_exhausted(&deps, &source, &order, 1, true, 2, "test-node", "")
        .await;

    assert_eq!(
        store.get_issue(source.id).unwrap().status,
        IssueStatus::Blocked,
        "selfheal 挂起语义：源单保持 Blocked 等重入"
    );
    assert_eq!(store.list_dispatches(source.id).unwrap().len(), 3);
    let comments = store.list_comments(source.id).unwrap();
    assert!(
        !comments.iter().any(|c| c.content.contains("🎩")),
        "PendingSelfheal 不落牌不落档案（自动重入语义）"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------------------------------------------------------------------------
// 修订评审漏斗：LLM 前置臂
// ---------------------------------------------------------------------------

#[tokio::test]
async fn review_malformed_block_counts_round_and_redispatches() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-malformed");
    let store = deps.store.as_ref();
    let source = source_issue(store, "坏块修订源单");
    let order =
        amendment_order_in_review(store, &source, Some("## 结论\n受阻\n<AMENDMENT>\nfiles:\n"));
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    seed_done_dispatch(store, order.id, "task-am-m1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("坏块修订路径必须闭环");
    assert!(
        reviewed,
        "moderator_loop=None 下 Ok(true) 即证明坏块在 LLM 之前被拒"
    );

    // 计一轮 + 定向重派（派发数 2，派发即转 in_progress）。
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    let chain = ledger.active_chain_for(source.id).unwrap();
    assert_eq!(chain.rounds, 1);
    assert_eq!(store.list_dispatches(order.id).unwrap().len(), 2);
    assert_eq!(
        store.get_issue(order.id).unwrap().status,
        IssueStatus::InProgress
    );
    // 拒因评论带 schema 指引。
    let comments = store.list_comments(order.id).unwrap();
    let rej = comments
        .iter()
        .find(|c| c.content.contains("修订包格式不合法"))
        .expect("必须有坏块拒因评论");
    assert!(rej.content.contains("AMENDMENT"), "{}", rej.content);
    assert!(rej.content.contains("1/2"), "拒因须报轮次：{}", rej.content);
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 预算耗尽主路径（技术总监机制批 3 终局后移语义）：链 failed +
/// 修订单取消 + **上溯产品**——产品修订单接棒修 PRD（自动派发），源单
/// 挂起（Blocked，不再终局收口），产品链新开待修订生效后自动重派。
#[tokio::test]
async fn review_budget_exhaustion_escalates_to_product_order() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-budget");
    let store = deps.store.as_ref();
    let source = source_issue(store, "预算耗尽源单");
    // 受理语义已成立：源单挂起。
    store
        .transition_issue(
            source.id,
            IssueStatus::Blocked,
            &nemesis_board::Actor::system("t"),
        )
        .unwrap();
    let order = amendment_order_in_review(store, &source, Some("## 结论\n<AMENDMENT>\n"));
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    // 预支一轮（max_amendment_rounds 缺省 2 → 本轮拒绝即耗尽）。
    ledger.record_round(source.id);
    seed_done_dispatch(store, order.id, "task-am-b1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("预算耗尽路径必须闭环");
    assert!(reviewed);

    // 链 failed（rounds=2）+ 修订单 Cancelled + 架构链烧尽**上溯产品**
    // （技术总监机制批 3 终局后移：预算耗尽不再终局收口——产品修订单
    // 接棒修 PRD，源单挂起待修订生效后自动重派）。
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    let chains = ledger.chains_for(source.id);
    assert_eq!(chains.len(), 2, "架构链 failed + 上溯产品新开产品链");
    assert_eq!(chains[0].state, "failed");
    assert_eq!(chains[0].rounds, 2);
    assert_eq!(chains[1].state, "active", "产品链待 PRD 修订生效");
    assert!(ledger.active_chain_for(source.id).is_some());
    assert_eq!(
        store.get_issue(order.id).unwrap().status,
        IssueStatus::Cancelled
    );
    assert_eq!(
        store.get_issue(source.id).unwrap().status,
        IssueStatus::Blocked,
        "源单挂起（不再终局收口）"
    );
    // 产品修订单在场：level=product、父单=源单、自动派发（InProgress）。
    let product_order = store
        .list_issues(&nemesis_board::IssueFilter::default())
        .unwrap()
        .into_iter()
        .find(|i| {
            i.origin.as_ref().is_some_and(|o| {
                o.origin_id == source.number
                    && o.origin_meta
                        .get("level")
                        .is_some_and(|l| l == crate::board::review::amendment::PRODUCT_LEVEL_KEY)
            })
        })
        .expect("架构链烧尽必须建产品修订单");
    assert_eq!(
        product_order.status,
        IssueStatus::InProgress,
        "产品修订单自动派发"
    );
    assert_eq!(product_order.parent_issue_id, Some(source.id));
    // 上溯评论点名产品修订单号（源单可见的暂停缘由）。
    let comments = store.list_comments(source.id).unwrap();
    let esc = comments
        .iter()
        .find(|c| c.content.contains("上溯产品"))
        .expect("必须有上溯产品评论");
    assert!(
        esc.content.contains(&product_order.number),
        "上溯评论须点名产品修订单：{}",
        esc.content
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[tokio::test]
async fn review_missing_delivery_rejects_cheap_without_llm() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-nodelivery");
    let store = deps.store.as_ref();
    let source = source_issue(store, "无交付源单");
    let order = amendment_order_in_review(store, &source, None);
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    seed_done_dispatch(store, order.id, "task-am-n1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("交付缺席路径必须闭环");
    assert!(reviewed, "Ok(true) 即证明交付缺席在 LLM 之前被廉价拒");

    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    assert_eq!(ledger.active_chain_for(source.id).unwrap().rounds, 1);
    assert_eq!(store.list_dispatches(order.id).unwrap().len(), 2);
    let comments = store.list_comments(order.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("修订交付缺席")),
        "{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[tokio::test]
async fn review_without_active_chain_parks_infra() {
    let (deps, _ws) = crate::board::review::tests::review_deps("am-nochain");
    let store = deps.store.as_ref();
    let source = source_issue(store, "无链源单");
    // 手工建修订单但不开链账本（fail-closed 判据）。
    let order = amendment_order_in_review(
        store,
        &source,
        Some(
            "## 结论\n<AMENDMENT>\nfiles:\n  - target: file:docs/prd.md\n    staged: prd.md\n</AMENDMENT>",
        ),
    );
    seed_done_dispatch(store, order.id, "task-am-c1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("无链路径必须闭环");
    assert!(reviewed);
    let comments = store.list_comments(order.id).unwrap();
    let parked = comments
        .iter()
        .find(|c| c.content.contains("无活跃挑战链"))
        .expect("必须有 fail-closed 停车评论");
    assert!(parked.content.contains("手工建"), "{}", parked.content);
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[tokio::test]
async fn review_valid_block_without_loop_defers_to_manual() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-valid-noloop");
    let store = deps.store.as_ref();
    let source = source_issue(store, "合法包源单");
    // 工作区被引用文件（target 在场，双根定位命中）。
    let docs = deps.workspace.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("prd.md"), "PRD v2 原文").unwrap();
    // 修订工作区 staged 文件（pack 预检目标）。
    let scratch = deps
        .workspace
        .join("board")
        .join("amendments")
        .join(format!("{}-R1", source.number));
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("prd.revised.md"), "PRD v3 修订全文").unwrap();
    let order = amendment_order_in_review(
        store,
        &source,
        Some(
            "## 结论\n复现成立\n<AMENDMENT>\nfiles:\n  - target: file:docs/prd.md\n    staged: prd.revised.md\nimpact:\n  - NB-x AC 引用 prd.md\n</AMENDMENT>",
        ),
    );
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    seed_done_dispatch(store, order.id, "task-am-v1");

    // moderator_loop=None：合法包进 LLM 臂 → resolve_review_agent_loop
    // None → Ok(false) 交人工兜底（终局处置不做，轮次不烧）。
    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("loop 未就绪路径必须闭环");
    assert!(!reviewed, "合法包无 loop 必须交人工兜底而非假装评审");

    // 无任何终局处置痕迹：状态不动、无拒因、无轮次。
    assert_eq!(
        store.get_issue(order.id).unwrap().status,
        IssueStatus::InReview
    );
    assert_eq!(store.list_dispatches(order.id).unwrap().len(), 1);
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    assert_eq!(ledger.active_chain_for(source.id).unwrap().rounds, 0);
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[tokio::test]
async fn review_valid_block_with_missing_staged_fails_cheap() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-missing-staged");
    let store = deps.store.as_ref();
    let source = source_issue(store, "缺staged源单");
    // target 文件在场（双根定位过）但 staged 缺席 → pack 预检拒绝。
    let docs = deps.workspace.join("docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("prd.md"), "PRD v2 原文").unwrap();
    let order = amendment_order_in_review(
        store,
        &source,
        Some(
            "## 结论\n<AMENDMENT>\nfiles:\n  - target: file:docs/prd.md\n    staged: 幽灵.md\n</AMENDMENT>",
        ),
    );
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    seed_done_dispatch(store, order.id, "task-am-s1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("缺 staged 路径必须闭环");
    assert!(reviewed, "pack 预检失败必须在 LLM 之前廉价拒");
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    assert_eq!(ledger.active_chain_for(source.id).unwrap().rounds, 1);
    let comments = store.list_comments(order.id).unwrap();
    let rej = comments
        .iter()
        .find(|c| c.content.contains("修订包预检失败"))
        .expect("必须有预检拒因评论");
    assert!(rej.content.contains("幽灵.md"), "{}", rej.content);
    assert!(
        rej.content.contains("AMENDMENT"),
        "拒因须带 schema 指引：{}",
        rej.content
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------------------------------------------------------------------------
// 预算耗尽分流（挑战回路批 5；流程恢复后 c 臂 = 停车转人工）
// ---------------------------------------------------------------------------

/// c 臂（流程恢复语义）：预算耗尽 × 影响面达阈 → 停车转人工，不自动重排。
/// max_amendment_rounds=1 + replan_min_scope=1 + 格式不合法块（影响面 1）：
/// 首轮拒绝即烧尽（1/1），影响面 1 ≥ 1 达阈 → 链 failed + 修订单
/// Cancelled + 源单停车（停车档案 challenge_budget_exhausted +
/// escalate_human 审计 + ⛔ 终局评论）；终结链 1 条 < 缺省上限 → gate 不关。
#[tokio::test]
async fn review_replan_arm_parks_for_human_at_budget_exhaustion() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-replan");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"challenge": {"max_amendment_rounds": 1, "replan_min_scope": 1}}}"#,
    )
    .unwrap();
    // 总监穷尽适配（停车出口接总监批3）：判不可达成 → c 臂停车终局语义对齐。
    crate::board::review::tests::attach_loop(
        &deps,
        std::sync::Arc::new(crate::board::review::tests::CapturingLlm {
            director_reply: Some(crate::board::review::tests::director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: crate::board::review::tests::review_json("FAIL", ""),
        }),
    );
    let store = deps.store.as_ref();
    let source = source_issue(store, "结构错源单");
    store
        .transition_issue(
            source.id,
            IssueStatus::Blocked,
            &nemesis_board::Actor::system("t"),
        )
        .unwrap();
    let order = amendment_order_in_review(store, &source, Some("## 结论\n<AMENDMENT>\n"));
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    seed_done_dispatch(store, order.id, "task-am-r1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("c 臂停车路径必须闭环");
    assert!(reviewed);

    // 链 failed + 修订单 Cancelled；不再定向重派修订单（派发数不涨）。
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    assert!(ledger.active_chain_for(source.id).is_none(), "链必须收口");
    assert_eq!(ledger.chains_for(source.id)[0].state, "failed");
    assert_eq!(
        store.get_issue(order.id).unwrap().status,
        IssueStatus::Cancelled
    );
    assert_eq!(store.list_dispatches(order.id).unwrap().len(), 1);
    assert_eq!(
        store.get_issue(source.id).unwrap().status,
        IssueStatus::Blocked,
        "源单保持挂起停车，不自动重排"
    );
    // 源单评论带挑战链终局说明（两层评论契约：中性事实评论前置 + 总监
    // 穷尽终局评论收尾）；不得出现重规划字样。
    let comments = store.list_comments(source.id).unwrap();
    let terminal = comments
        .iter()
        .find(|c| c.content.contains("挑战链终局（计划结构错）"))
        .expect("必须有挑战链终局停车评论");
    assert!(
        terminal.content.contains("已停止自动处理"),
        "{}",
        terminal.content
    );
    assert!(
        comments.iter().any(|c| c.content.contains("请人工裁决")),
        "总监穷尽终局评论必须亮人工牌：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("重规划")),
        "结构性矛盾不得自动重排：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // 停车档案：源单名下落盘，stop_kind = challenge_budget_exhausted。
    let raw = std::fs::read_to_string(nemesis_board::handoff::handoff_path(&ws, &source.number))
        .expect("停车档案必须落盘");
    let doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc["stop_kind"], "challenge_budget_exhausted");
    assert_eq!(doc["suggested_action"], "manual_check");
    // 审计留痕 escalate_human（转人工决策）；无重规划触发痕；
    // gate 未关（终结链 1 < 缺省 2）。
    let audit = store.list_activity(source.id).unwrap();
    assert!(
        audit.iter().any(|a| a.action == "auto_decide"
            && a.details
                .as_deref()
                .unwrap_or("")
                .contains("\"decision\":\"escalate_human\"")),
        "{:?}",
        audit.iter().map(|a| &a.action).collect::<Vec<_>>()
    );
    assert!(
        !audit.iter().any(|a| a
            .details
            .as_deref()
            .unwrap_or("")
            .contains("challenge_replan_triggered")),
        "不得触发重规划审计：{:?}",
        audit.iter().map(|a| &a.action).collect::<Vec<_>>()
    );
    // gate 机器事实在 board.db `challenge_gate` 表（批4-4）。
    assert!(
        store.challenge_gate_of(source.id).unwrap().is_none(),
        "终结链 1 条未达缺省上限，gate 不得提前关闭"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 击杀链形状回归锁（处置链重设计批 1）：首轮拒绝永不触发 c 臂
/// ——影响面达阈（1 ≥ 1）也要先烧修订预算；计算器样板实证的「预检
/// 失败首轮即取消修订单升格处置」路径从此不存在。
#[tokio::test]
async fn review_first_round_reject_never_triggers_replan() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-first-round");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"challenge": {"max_amendment_rounds": 2, "replan_min_scope": 1}}}"#,
    )
    .unwrap();
    let store = deps.store.as_ref();
    let source = source_issue(store, "首轮拒绝源单");
    store
        .transition_issue(
            source.id,
            IssueStatus::Blocked,
            &nemesis_board::Actor::system("t"),
        )
        .unwrap();
    let order = amendment_order_in_review(store, &source, Some("## 结论\n<AMENDMENT>\n"));
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    seed_done_dispatch(store, order.id, "task-am-fr1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("首轮拒绝路径必须闭环");
    assert!(reviewed);

    // 链 active（rounds=1）+ 修订单定向重派（预算内 a 臂）——不是 replan。
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    let chain = ledger
        .active_chain_for(source.id)
        .expect("首轮拒绝不得收链");
    assert_eq!(chain.rounds, 1);
    assert_eq!(
        store.get_issue(order.id).unwrap().status,
        IssueStatus::InProgress,
        "修订单预算内重派（a 臂）而非取消（c 臂）"
    );
    assert_eq!(store.list_dispatches(order.id).unwrap().len(), 2);
    assert_eq!(
        store.get_issue(source.id).unwrap().status,
        IssueStatus::Blocked,
        "源单保持挑战挂起（链活跃）"
    );
    let comments = store.list_comments(source.id).unwrap();
    assert!(
        !comments.iter().any(|c| c.content.contains("计划结构错")),
        "源单不得有 replan 终局评论：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------------------------------------------------------------------------
// 修订工作区双根定位（处置链重设计批 1 缺陷①根修）
// ---------------------------------------------------------------------------

/// 建看板项目行 + 磁盘目录（可选 code/ 子目录）：双根 scratch 测试夹具。
fn board_project_with_dir(
    store: &nemesis_board::BoardStore,
    home: &Path,
    name: &str,
    with_code_dir: bool,
) -> (nemesis_board::Project, PathBuf) {
    let dir = home.join("projects").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    if with_code_dir {
        std::fs::create_dir_all(dir.join("code")).unwrap();
    }
    let project = store
        .create_project(
            name,
            "测试项目",
            None,
            "",
            "",
            Some(dir.to_str().unwrap()),
            None,
            "project-dev",
        )
        .unwrap();
    (project, dir)
}

/// 项目归属修订单形态：[`amendment_order_in_review`] + project_id 钉项目
/// 行（评审侧按项目目录裁决修订工作区根）。
fn project_amendment_order_in_review(
    store: &nemesis_board::BoardStore,
    source: &nemesis_board::Issue,
    project_id: i64,
    delivery: Option<&str>,
) -> nemesis_board::Issue {
    let reviewer = nemesis_board::Actor::agent("node-a");
    let order = store
        .create_issue(NewIssue {
            title: format!("修订：{}（R1）", source.number),
            description: "修订事实面（受理模板）".to_string(),
            priority: source.priority,
            acceptance_criteria: Some("修订包三件套 + 复现记录".to_string()),
            parent_issue_id: Some(source.id),
            project_id: Some(project_id),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: nemesis_board::AMENDMENT_ORIGIN_TYPE.into(),
                origin_id: source.number.clone(),
                origin_meta: Default::default(),
            }),
            required_profession: Some("architecture".to_string()),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(
            order.id,
            Some(nemesis_board::ExecutionTier::Cluster),
            &reviewer,
        )
        .unwrap();
    store
        .transition_issue(order.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    store
        .transition_issue(order.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    if let Some(text) = delivery {
        store
            .add_comment(NewComment {
                issue_id: order.id,
                author: nemesis_board::Actor::agent("node-b"),
                content: text.to_string(),
                parent_id: None,
                ctype: CommentType::Delivery,
            })
            .unwrap();
    }
    order
}

/// 执行根 scratch 定位（缺陷①根修效果面）：code/ 在场项目，worker 修订
/// 包落执行根（code/board/amendments/）——预检必须在执行根命中（旧代码
/// 按项目根找 → 恒 miss → 「修订包预检失败」击杀链第④步）。预检通过
/// 探针：进 LLM 臂后 loop 未注入 → Ok(false)，轮次零消耗。
#[tokio::test]
async fn review_precheck_finds_pack_in_exec_root_under_code_dir() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-execroot");
    let store = deps.store.as_ref();
    let (project, proj_dir) = board_project_with_dir(store, &deps.home, "execroot", true);
    let source = source_issue(store, "执行根修订源单");
    let scratch = proj_dir
        .join("code")
        .join("board")
        .join("amendments")
        .join(format!("{}-R1", source.number));
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("prd.revised.md"), "PRD v3 修订全文").unwrap();
    let order = project_amendment_order_in_review(
        store,
        &source,
        project.id,
        Some(
            "## 结论\n复现成立\n<AMENDMENT>\nfiles:\n  - target: file:docs/prd.md\n    staged: prd.revised.md\n</AMENDMENT>",
        ),
    );
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    seed_done_dispatch(store, order.id, "task-am-er1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("执行根预检路径必须闭环");
    assert!(
        !reviewed,
        "预检通过（执行根命中）→ 进 LLM 臂 → loop 未注入 → 交人工兜底"
    );
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    assert_eq!(
        ledger.active_chain_for(source.id).unwrap().rounds,
        0,
        "预检通过不烧轮次"
    );
    assert!(
        !store
            .list_comments(order.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("修订包预检失败")),
        "执行根命中不得有预检拒因"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// repo 根回探（处置链重设计批 1）：code/ 在场但修订包落在仓库根（历史
/// 修订单/平铺形态）——执行根未命中时回探仓库根，命中即改用该根评审，
/// 不拒、不计轮、不升格。
#[tokio::test]
async fn review_precheck_falls_back_to_repo_root_pack() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-reporoot");
    let store = deps.store.as_ref();
    let (project, proj_dir) = board_project_with_dir(store, &deps.home, "reporoot", true);
    let source = source_issue(store, "仓库根修订源单");
    let scratch = proj_dir
        .join("board")
        .join("amendments")
        .join(format!("{}-R1", source.number));
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("prd.revised.md"), "PRD v3 修订全文").unwrap();
    let order = project_amendment_order_in_review(
        store,
        &source,
        project.id,
        Some(
            "## 结论\n复现成立\n<AMENDMENT>\nfiles:\n  - target: file:docs/prd.md\n    staged: prd.revised.md\n</AMENDMENT>",
        ),
    );
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    seed_done_dispatch(store, order.id, "task-am-rr1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("仓库根回探路径必须闭环");
    assert!(
        !reviewed,
        "仓库根回探命中 → 预检通过 → LLM 臂 → loop 未注入 → 交人工兜底"
    );
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    assert_eq!(
        ledger.active_chain_for(source.id).unwrap().rounds,
        0,
        "回探命中不烧轮次不拒修订"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 双 miss 预检失败（处置链重设计批 1）：执行根与仓库根都找不到 staged
/// → 拒绝照旧，但错误信息带双根现场（worker 可自纠）；影响面 = 修订
/// 单据数（无 +1 膨胀），首轮拒绝走预算内 a 臂重派。
#[tokio::test]
async fn review_precheck_dual_miss_reports_both_roots() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-dualmiss");
    let store = deps.store.as_ref();
    let (project, proj_dir) = board_project_with_dir(store, &deps.home, "dualmiss", true);
    let source = source_issue(store, "双miss源单");
    let order = project_amendment_order_in_review(
        store,
        &source,
        project.id,
        Some(
            "## 结论\n<AMENDMENT>\nfiles:\n  - target: file:docs/prd.md\n    staged: 幽灵.md\n</AMENDMENT>",
        ),
    );
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    seed_done_dispatch(store, order.id, "task-am-dm1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("双 miss 路径必须闭环");
    assert!(reviewed);
    let comments = store.list_comments(order.id).unwrap();
    let rej = comments
        .iter()
        .find(|c| c.content.contains("修订包预检失败"))
        .expect("必须有预检拒因评论");
    assert!(rej.content.contains("幽灵.md"), "{}", rej.content);
    assert!(
        rej.content.contains("双根探测现场"),
        "拒因必须带双根现场：{}",
        rej.content
    );
    assert!(
        rej.content.contains("code"),
        "拒因现场须含执行根（code/ 子目录）路径：{}",
        rej.content
    );
    assert!(
        rej.content.contains(proj_dir.to_string_lossy().as_ref()),
        "拒因现场须含仓库根路径：{}",
        rej.content
    );
    // 首轮拒绝（影响面 0 < 缺省阈 2）→ 预算内重派。
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    assert_eq!(ledger.active_chain_for(source.id).unwrap().rounds, 1);
    assert_eq!(store.list_dispatches(order.id).unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// b 臂 + gate 关闭落账（max_chains_per_issue=1 → 预算耗尽即达链上限）：
/// 链 failed + gate 关闭（board.db `challenge_gate` 行锚定 intent + 人读
/// 通知评论）；技术总监机制批 3 终局后移——预算耗尽不再终局收口，上溯
/// 产品建产品修订单，修订烧尽诊断包（含受理时入账的受质疑约束源）并入
/// 产品修订单描述，源单挂起（Blocked）待 PRD 修订。
#[tokio::test]
async fn review_budget_exhaustion_closes_gate_and_emits_diagnosis() {
    let (deps, ws) = crate::board::review::tests::review_deps("am-budget-gate");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"challenge": {"max_amendment_rounds": 1, "max_chains_per_issue": 1}}}"#,
    )
    .unwrap();
    let store = deps.store.as_ref();
    let source = source_issue(store, "预算gate源单");
    store
        .transition_issue(
            source.id,
            IssueStatus::Blocked,
            &nemesis_board::Actor::system("t"),
        )
        .unwrap();
    let order = amendment_order_in_review(store, &source, Some("## 结论\n<AMENDMENT>\n"));
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    ledger.open_chain(source.id, order.id);
    ledger.set_chain_constraints(source.id, vec!["file:docs/prd.md".into()]);
    seed_done_dispatch(store, order.id, "task-am-bg1");

    let reviewed = review_amendment_order(&deps, order.id, &ReviewCtx::first_stage())
        .await
        .expect("预算耗尽+gate 关闭路径必须闭环");
    assert!(reviewed);

    // 链 failed + 修订单 Cancelled + gate 关闭（表行锚定 intent）。
    let ledger = nemesis_board::ChallengeChainLedger::load(&ws);
    assert_eq!(ledger.chains_for(source.id)[0].state, "failed");
    let gate = store
        .challenge_gate_of(source.id)
        .unwrap()
        .expect("达链上限必须关 gate（board.db challenge_gate 行）");
    assert_eq!(gate.chains, 1);
    let expected_intent = {
        let source_now = store.get_issue(source.id).unwrap();
        let target = store
            .list_dispatches(source.id)
            .unwrap()
            .last()
            .map(|d| d.worker_id.clone());
        nemesis_board::intent_fingerprint_of_issue(&source_now, target.as_deref())
    };
    assert_eq!(
        gate.intent_hash, expected_intent,
        "gate 锚 = 关闭时点源单 intent 指纹"
    );
    // 人读通知评论（纯展示——机器事实在表行，本断言不再解析评论）。
    let comments = store.list_comments(source.id).unwrap();
    let notice = comments
        .iter()
        .find(|c| c.content.starts_with(nemesis_board::CHALLENGE_GATE_MARKER))
        .expect("必须有 gate 通知评论");
    assert!(
        notice.content.contains("1 条"),
        "通知正文带终结链数：{}",
        notice.content
    );
    // 通知评论不携带机器契约：首行无旧版 `| chains=… | intent=…` 形态。
    assert!(
        !notice.content.contains("intent="),
        "gate 评论不得再承载机器契约：{}",
        notice.content
    );
    // b 臂（终局后移）：诊断包不再落源单评论，随上溯并入产品修订单描述
    // （修订烧尽诊断包 + 受质疑约束源），源单挂起待 PRD 修订。
    assert_eq!(
        store.get_issue(source.id).unwrap().status,
        IssueStatus::Blocked,
        "架构链烧尽 → 上溯产品，源单挂起（不终局收口）"
    );
    let product_order = store
        .list_issues(&nemesis_board::IssueFilter::default())
        .unwrap()
        .into_iter()
        .find(|i| {
            i.origin.as_ref().is_some_and(|o| {
                o.origin_id == source.number
                    && o.origin_meta
                        .get("level")
                        .is_some_and(|l| l == crate::board::review::amendment::PRODUCT_LEVEL_KEY)
            })
        })
        .expect("预算耗尽必须上溯建产品修订单");
    let desc = &product_order.description;
    assert!(desc.contains("修订烧尽诊断包"), "{}", desc);
    assert!(
        desc.contains("file:docs/prd.md"),
        "诊断包须带受理时入账的受质疑约束源：{}",
        desc
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------------------------------------------------------------------------
// 意图锚过粗问询闸（挑战回路批 6 AC-5；纯注入矩阵，无 LLM 无静态槽）
// ---------------------------------------------------------------------------

use nemesis_types::agent::{QuestionAsker, QuestionOutcome, QuestionRequest};

/// 罐头作答 broker（可测内核注入用）：`reply` 收到请求后给出作答
/// （允许臂从请求里取真选项原文回填，不硬编码副本）；每次 ask 记录请求
/// （契约断言面）。
struct CannedAsker {
    reply: Box<dyn Fn(&QuestionRequest) -> Result<QuestionOutcome, String> + Send + Sync>,
    seen: parking_lot::Mutex<Vec<QuestionRequest>>,
}

impl CannedAsker {
    fn with(
        reply: impl Fn(&QuestionRequest) -> Result<QuestionOutcome, String> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            reply: Box::new(reply),
            seen: parking_lot::Mutex::new(Vec::new()),
        })
    }
}

impl QuestionAsker for CannedAsker {
    fn ask(&self, request: QuestionRequest) -> Result<QuestionOutcome, String> {
        self.seen.lock().push(request.clone());
        (self.reply)(&request)
    }
}

#[tokio::test]
async fn anchor_gate_no_asker_rejects_conservatively() {
    // 无人在场管道（headless/测试/未装配）= 直接保守拒，不发卡不等窗。
    match resolve_anchor_gate(None, "问询正文").await {
        AnchorGate::Reject("no_asker") => {}
        other => panic!("期望保守拒 no_asker，实得 {other:?}"),
    }
}

#[tokio::test]
async fn anchor_gate_allow_via_first_option_and_request_contract() {
    let seen = Arc::new(parking_lot::Mutex::new(Vec::<QuestionRequest>::new()));
    let seen_for_reply = Arc::clone(&seen);
    let asker = CannedAsker::with(move |req| {
        seen_for_reply.lock().push(req.clone());
        Ok(QuestionOutcome::Answered(vec![req.options[0].clone()]))
    });
    match resolve_anchor_gate(
        Some(asker as Arc<dyn QuestionAsker>),
        "锚 A 与锚 B 是否等价？",
    )
    .await
    {
        AnchorGate::Allow => {}
        other => panic!("首选项作答必须放行，实得 {other:?}"),
    }
    let reqs = seen.lock();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    // 问询卡契约：两选项单选、有界等待窗（不做成盲等停车）、正文透传、
    // bq- 前缀 ID、挂 system 卡（无聊天会话）、不绕免打扰。
    assert_eq!(req.options.len(), 2);
    assert!(!req.multi);
    assert_eq!(req.timeout_secs, 300);
    assert_eq!(req.question, "锚 A 与锚 B 是否等价？");
    assert!(req.question_id.starts_with("bq-"));
    assert_eq!(req.chat_id, "system");
    assert!(req.session_key.is_empty());
    assert!(!req.bypass_auto_approve);
    assert!(req.fields.is_empty());
}

#[tokio::test]
async fn anchor_gate_user_rejected_via_second_option() {
    let asker =
        CannedAsker::with(|req| Ok(QuestionOutcome::Answered(vec![req.options[1].clone()])));
    match resolve_anchor_gate(Some(asker as Arc<dyn QuestionAsker>), "问询正文").await {
        AnchorGate::Reject("user_rejected") => {}
        other => panic!("保守项作答必须保守拒，实得 {other:?}"),
    }
}

#[tokio::test]
async fn anchor_gate_timeout_rejects() {
    let asker = CannedAsker::with(|_req| Ok(QuestionOutcome::Timeout));
    match resolve_anchor_gate(Some(asker as Arc<dyn QuestionAsker>), "问询正文").await {
        AnchorGate::Reject("timeout") => {}
        other => panic!("超时必须保守拒，实得 {other:?}"),
    }
}

#[tokio::test]
async fn anchor_gate_estop_cancel_rejects() {
    // 急停 broker 强制了结（Cancelled）= 冻结语义：保守拒停车，不继续生效面。
    let asker = CannedAsker::with(|_req| Ok(QuestionOutcome::Cancelled));
    match resolve_anchor_gate(Some(asker as Arc<dyn QuestionAsker>), "问询正文").await {
        AnchorGate::Reject("estop_cancelled") => {}
        other => panic!("急停取消必须保守拒，实得 {other:?}"),
    }
}

#[tokio::test]
async fn anchor_gate_broker_error_rejects() {
    let asker = CannedAsker::with(|_req| Err("pending 锁中毒".to_string()));
    match resolve_anchor_gate(Some(asker as Arc<dyn QuestionAsker>), "问询正文").await {
        AnchorGate::Reject("broker_error") => {}
        other => panic!("broker 故障必须保守拒，实得 {other:?}"),
    }
}

#[tokio::test]
async fn anchor_gate_form_answer_rejects_defensively() {
    // 选项形态请求不可能合法收到表单作答——防御臂保守拒，不猜。
    let asker = CannedAsker::with(|_req| {
        Ok(QuestionOutcome::AnsweredForm(
            [("k".to_string(), "v".to_string())].into_iter().collect(),
        ))
    });
    match resolve_anchor_gate(Some(asker as Arc<dyn QuestionAsker>), "问询正文").await {
        AnchorGate::Reject("malformed_answer") => {}
        other => panic!("表单作答必须防御性保守拒，实得 {other:?}"),
    }
}

#[test]
fn amendment_review_prompt_declares_anchor_coarse_contract() {
    // 漂移闸：两份评审 prompt 的输出契约必须教 intent_anchor_coarse/
    // anchor_question——prompt 侧 instruction 被删而字段留在 ReviewOutput
    // = 申报面静默消失（特性失效且无人察觉）。
    let (deps, _ws) = crate::board::review::tests::review_deps("am-anchor-prompt");
    let store = deps.store.as_ref();
    let source = source_issue(store, "锚问询契约单");
    let order = amendment_order_in_review(store, &source, None);
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&deps.workspace);
    let chain = ledger.open_chain(source.id, order.id);
    let prompt = build_amendment_review_prompt(
        &source,
        &order,
        &chain,
        3,
        &nemesis_board::AmendmentBlock::default(),
        Path::new("nonexistent-scratch"),
        "交付正文",
    );
    assert!(
        prompt.contains("\"intent_anchor_coarse\""),
        "修订评审输出契约必须带 intent_anchor_coarse 字段"
    );
    assert!(prompt.contains("intent_anchor_coarse=true"));
    assert!(prompt.contains("anchor_question"));
    let rp = build_reproduction_review_prompt(&source, &order, &chain, 3, "复现申报正文");
    assert!(
        rp.contains("\"intent_anchor_coarse\""),
        "复现审查输出契约必须带 intent_anchor_coarse 字段"
    );
    assert!(rp.contains("anchor_question"));
}

/// 三根定位（真机 NB-39 R2 实证根修）：code/ 在场项目，target 不含 code/
/// 前缀（执行根形态）经第三根命中；含 code/ 前缀（档案目录形态，与源单
/// AC 锚点同形态）经第二根命中——同文件两形态定位等价；三根全 miss =
/// 诚实拒（修订不凭空造文件）。
#[test]
fn locate_amendment_target_triple_root_and_all_miss() {
    let (deps, _ws) = crate::board::review::tests::review_deps("am-locate3");
    let store = deps.store.as_ref();
    let (project, proj_dir) = board_project_with_dir(store, &deps.home, "locate3", true);
    std::fs::create_dir_all(proj_dir.join("code").join("docs")).unwrap();
    std::fs::write(proj_dir.join("code").join("docs").join("report.md"), "x").unwrap();
    let primary = deps.workspace.clone();
    let proj_root = project_archive_root(project.directory.as_deref()).unwrap();
    // 执行根形态（schema 示例同款，不含 code/ 前缀）→ 第三根命中。
    let expected = proj_dir
        .join("code")
        .join("docs")
        .join("report.md")
        .canonicalize()
        .unwrap();
    let hit = locate_amendment_target(&primary, Some(&proj_root), "docs/report.md").unwrap();
    assert_eq!(hit, expected);
    // 档案目录形态（AC 锚点同款，含 code/ 前缀）→ 第二根命中，同一文件。
    let hit2 = locate_amendment_target(&primary, Some(&proj_root), "code/docs/report.md").unwrap();
    assert_eq!(hit2, hit);
    // 三根全 miss → 诚实拒。
    let err = locate_amendment_target(&primary, Some(&proj_root), "docs/absent.md").unwrap_err();
    assert!(err.contains("三根均未命中"), "{err}");
    // 非项目（无档案目录）= 单根：档案目录下的文件不可达（行为与旧实现一致）。
    assert!(locate_amendment_target(&primary, None, "docs/report.md").is_err());
}

/// 评审提示词 files 节必须带 target 三根语义注记（真机 NB-39 R1 实证：
/// 评审 LLM 缺语义依据时自行发明「工作区根 = code/」并要求改写合法
/// target——注记在场即堵死该失败模式）。
#[test]
fn amendment_review_prompt_declares_target_root_semantics() {
    let (deps, _ws) = crate::board::review::tests::review_deps("am-prompt-roots");
    let store = deps.store.as_ref();
    let source = source_issue(store, "根语义注记源单");
    let order = amendment_order_in_review(store, &source, None);
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&deps.workspace);
    let chain = ledger.open_chain(source.id, order.id);
    let block = nemesis_board::AmendmentBlock {
        files: vec![nemesis_board::AmendmentFile {
            target: "file:docs/report.md".into(),
            staged: "report.revised.md".into(),
        }],
        ..Default::default()
    };
    let prompt = build_amendment_review_prompt(
        &source,
        &order,
        &chain,
        3,
        &block,
        Path::new("nonexistent-scratch"),
        "交付正文",
    );
    assert!(
        prompt.contains("三根依次定位"),
        "files 节必须带三根定位语义注记"
    );
    assert!(
        prompt.contains("不得以路径形态为由要求改写或判 FAIL"),
        "files 节必须带评审不得纠偏合法 target 的禁令"
    );
}
