//! Swarm：三态处置决策表单测（纯函数，零 I/O）。
//!
//! 评审 I/O 链路（评论/状态转移/重派）由 cluster-uat 端到端覆盖；
//! 此处钉死决策表的全部边界组合，防三态语义回归。全自动流转 / 追加
//! `unlimited`（无限模式）维度用例。

use super::*;

use nemesis_board::ReviewVerdict;

// ---------- decide_review_action ----------

#[test]
fn pass_with_auto_accept_moves_to_done() {
    assert_eq!(
        decide_review_action(ReviewVerdict::Pass, 0, 2, true, false, None),
        ReviewAction::AutoAccept
    );
}

#[test]
fn pass_without_auto_accept_stays_in_review() {
    // 默认配置（auto_accept=false）：PASS 只出意见不越权。无限模式不改变
    // PASS 语义（收货仍由 auto_accept 单独授权）。
    assert_eq!(
        decide_review_action(ReviewVerdict::Pass, 0, 2, false, false, None),
        ReviewAction::SuggestManual
    );
    assert_eq!(
        decide_review_action(ReviewVerdict::Pass, 9, 2, false, true, None),
        ReviewAction::SuggestManual
    );
}

#[test]
fn fail_redispatches_while_budget_remains() {
    // round=0（首派失败）与 round=1（一次重派后仍失败）都还剩预算。
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 0, 2, false, false, None),
        ReviewAction::Redispatch
    );
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 1, 2, false, false, None),
        ReviewAction::Redispatch
    );
}

#[test]
fn fail_at_budget_limit_escalates() {
    // round=2 >= max_redispatch=2 → 保险丝熔断，转人工。
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 2, 2, false, false, None),
        ReviewAction::EscalateHuman
    );
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 3, 2, true, false, None),
        ReviewAction::EscalateHuman
    );
}

#[test]
fn fail_with_zero_budget_never_redispatches() {
    // max_redispatch=0 = 关闭自动重派（FAIL 直转人工）。
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 0, 0, false, false, None),
        ReviewAction::EscalateHuman
    );
}

#[test]
fn unsure_always_escalates() {
    assert_eq!(
        decide_review_action(ReviewVerdict::Unsure, 0, 2, false, false, None),
        ReviewAction::EscalateHuman
    );
    assert_eq!(
        decide_review_action(ReviewVerdict::Unsure, 5, 2, true, false, None),
        ReviewAction::EscalateHuman
    );
}

// ---------- 无限模式（board.unlimited_mode）----------

#[test]
fn unlimited_ignores_redispatch_budget() {
    // 预算耗尽（round>=max）甚至 max=0，无限模式下 FAIL 都继续重派。
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 2, 2, false, true, None),
        ReviewAction::Redispatch
    );
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 42, 2, true, true, None),
        ReviewAction::Redispatch
    );
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 0, 0, false, true, None),
        ReviewAction::Redispatch
    );
}

#[test]
fn unlimited_unsure_redispatches_instead_of_escalating() {
    // 无限模式：UNSURE 带「无法定案」意见继续重派，不转人工。
    assert_eq!(
        decide_review_action(ReviewVerdict::Unsure, 0, 2, false, true, None),
        ReviewAction::Redispatch
    );
    assert_eq!(
        decide_review_action(ReviewVerdict::Unsure, 7, 2, true, true, None),
        ReviewAction::Redispatch
    );
}

// ---------- 差距分类短路（NB-43：plan_defect 重派无法修复）----------

#[test]
fn fail_with_plan_defect_escalates_regardless_of_budget() {
    // 评审自报 gap_kind=plan_defect（输入基线缺席/历史不可证明等重做
    // 无法修复形态）：有限预算直接升级不烧重派；无限预算**不豁免**
    // （unlimited 放大重派次数不是无视重派无解，与 FailClassPolicy
    // Freeze 同哲学）。
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 0, 2, false, false, Some("plan_defect")),
        ReviewAction::EscalateHuman
    );
    assert_eq!(
        decide_review_action(ReviewVerdict::Fail, 42, 2, true, true, Some("plan_defect")),
        ReviewAction::EscalateHuman
    );
}

#[test]
fn plan_defect_only_short_circuits_fail_verdict() {
    // 短路只咬 FAIL：PASS/UNSURE 带 plan_defect 声明不改变原语义
    // （UNSURE 照旧转人工/无限重派；防评审误标放大射程）。
    assert_eq!(
        decide_review_action(ReviewVerdict::Pass, 0, 2, true, false, Some("plan_defect")),
        ReviewAction::AutoAccept
    );
    assert_eq!(
        decide_review_action(
            ReviewVerdict::Unsure,
            0,
            2,
            false,
            false,
            Some("plan_defect")
        ),
        ReviewAction::EscalateHuman
    );
    // 未知/伪造值按 None 处理（白名单只认 plan_defect），照旧走预算决策表。
    assert_eq!(
        decide_review_action(
            ReviewVerdict::Fail,
            0,
            2,
            false,
            false,
            Some("worker_screwed_up")
        ),
        ReviewAction::Redispatch
    );
}

// ---------- render_reasons ----------

#[test]
fn reasons_render_as_bullet_list() {
    let s = render_reasons(&["自检对照成立".to_string(), "交付物齐全".to_string()]);
    assert!(s.contains("- 自检对照成立"));
    assert!(s.contains("- 交付物齐全"));
}

#[test]
fn empty_reasons_get_honest_note() {
    let s = render_reasons(&[]);
    assert!(s.contains("未给出理由"));
}

// ---------- #0 前置修复回归：AutoAccept → on_issue_settled 补派链 ----------
//
// 断链回归（全自动流转交付物 #0）：AutoAccept 收货必须触发
// `on_issue_settled`（父单状态同步 + 依赖子单补派）——修复前
// `transition_issue(done)` 后直接返回，依赖子单停在 backlog 永不派出、
// 父单永不收口。夹具：parent + sub1 + sub2（sub2 依赖 sub1，显式 worker
// 指派绕过匹配器），`auto_accept_and_settle(sub1)` 后同步断言：
//   - sub1 = done
//   - sub2 = in_progress + list_dispatches 非空（补派已发车）
//   - parent = in_progress（首张子单派出联动）

fn settle_deps_with_store(
    name: &str,
    sub2_depends_on_sub1: bool,
) -> (
    BoardReviewDeps,
    nemesis_board::Issue,
    nemesis_board::Issue,
    nemesis_board::Issue,
) {
    use nemesis_board::{Actor, AssignmentType, NewIssue};
    use nemesis_cluster::cluster::Cluster;
    use nemesis_cluster::types::ClusterConfig;

    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-review-settle-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    store.ensure_default_channels().unwrap();

    // Cluster::new 仅内存态（无 socket，同 board_bus/agent_factory 测试）；
    // dispatch_issue_core 过 rpc_client_arc() 闸需要 Some——注入空客户端
    // （无 resolver，spawn 出的真实 RPC 送达快速失败 → 派发行标 FAILED +
    // 系统评论，均不影响下方同步断言）。
    let cluster = Arc::new(Cluster::new(ClusterConfig {
        node_id: "node-a".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: String::new(),
    }));
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    // （派发目标校验前置）：dispatch_issue_core 现在在解析
    // 失败处显式拒绝（「未知节点」），注册表为空会让派发/重派折戟。脚手架
    // 注册测试常用的 worker 节点（保持原测试意图：测派发决策链，不是测
    // 未注册目标容忍度）。
    for id in ["node-b", "node-c", "node-d"] {
        // 地址必须逐节点独立：merge_real_node_info 的占位升级语义会把
        // 「同地址旧条目」当占位符移除（真注册表不变式），共用地址会让
        // 先注册的节点被后注册的依次顶掉。
        cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
            id: id.to_string(),
            name: format!("{id}-name"),
            address: format!("127.0.0.1:199{}", id.chars().last().unwrap()),
            rpc_port: 0,
            addresses: Vec::new(),
            role: nemesis_cluster::types::NodeRole::Worker,
            category: "development".to_string(),
            capabilities: Vec::new(),
            tags: Vec::new(),
            professions: Vec::new(),
            tier: None,
            agents: Vec::new(),
            runtime_backend: None,
            node_type: "agent".to_string(),
            build: String::new(),
            security_level: None,
        });
    }

    let creator = Actor::agent("node-a");
    let parent = store
        .create_issue(NewIssue {
            title: "回归父单".to_string(),
            description: "P2 #0 回归夹具".to_string(),
            priority: 2,
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let sub1 = store
        .create_issue(NewIssue {
            title: "回归子单1".to_string(),
            description: String::new(),
            priority: 2,
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let sub2 = store
        .create_issue(NewIssue {
            title: "回归子单2".to_string(),
            description: String::new(),
            priority: 2,
            assignee: Some(AssignmentType::Worker),
            assignee_id: Some("node-b".to_string()),
            creator,
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    // 双档：sub2 显式指派集群节点形态（node-b）→ 夹具钉 cluster 档
    //（backlog 窗口内），补派链走集群路径——默认本地档下集群节点名会被
    // 档位前置闸 loud 拒（双档语义如此，非回归）。
    store
        .set_issue_execution(
            sub2.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &Actor::agent("node-a"),
        )
        .unwrap();
    if sub2_depends_on_sub1 {
        store.set_issue_dependencies(sub2.id, &[sub1.id]).unwrap();
    }

    let deps = BoardReviewDeps {
        store,
        workspace: dir.clone(),
        home: dir,
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };
    (deps, parent, sub1, sub2)
}

#[tokio::test]
async fn auto_accept_triggers_on_issue_settled_chain() {
    use nemesis_board::IssueStatus;

    let (deps, parent, sub1, sub2) = settle_deps_with_store("chain", true);

    auto_accept_and_settle(&deps, sub1.id, &["自检对照成立".to_string()])
        .expect("auto_accept_and_settle 必须成功");

    assert_eq!(
        deps.store.get_issue(sub1.id).unwrap().status,
        IssueStatus::Done,
        "收货子单应落 done"
    );
    assert_eq!(
        deps.store.get_issue(sub2.id).unwrap().status,
        IssueStatus::InProgress,
        "T1-2 断链回归：依赖子单必须被补派（backlog → in_progress）"
    );
    assert!(
        !deps.store.list_dispatches(sub2.id).unwrap().is_empty(),
        "补派子单应有派发登记行"
    );
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InProgress,
        "首张子单派出后父单应联动 in_progress"
    );
}

#[tokio::test]
async fn auto_accept_settle_spares_unrelated_sub() {
    use nemesis_board::IssueStatus;

    // 无依赖边的兄弟子单：settle 联动只补派 dependents，不得误派/误收。
    let (deps, parent, sub1, sub2) = settle_deps_with_store("nodep", false);

    auto_accept_and_settle(&deps, sub1.id, &[]).expect("auto_accept_and_settle 必须成功");

    assert_eq!(
        deps.store.get_issue(sub1.id).unwrap().status,
        IssueStatus::Done
    );
    assert_eq!(
        deps.store.get_issue(sub2.id).unwrap().status,
        IssueStatus::Backlog,
        "无依赖边的兄弟子单不得被误派"
    );
    assert!(
        deps.store.list_dispatches(sub2.id).unwrap().is_empty(),
        "无依赖边的兄弟子单不应有派发行"
    );
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::Backlog,
        "子单未全部落定时父单不得联动"
    );
}

// ---------- unknown 销账显形（BUG 2026-12-01）：收货 done 机器销账 + 显形评论 ----------
//
// 夹具：sub1 预置未知批次（system 评论 unknown: 行，persist_unknowns 同款
// 形态）→ auto_accept_and_settle → 断言：done 转移在批后（finish ④ 机器
// 销账）、显形 system 评论在场且不夹带 unknown: 行（防自成为新批次）、
// 结构化投影清零（收口闸 ④ 放行同口径）。

#[tokio::test]
async fn auto_accept_settle_adjudicates_unknowns_with_manifest() {
    use nemesis_board::models::{CommentType, NewComment};
    use nemesis_board::{Actor, IssueStatus};

    let (deps, _parent, sub1, _sub2) = settle_deps_with_store("unknown-manifest", false);

    deps.store
        .add_comment(NewComment {
            issue_id: sub1.id,
            author: Actor::system("board-review"),
            content:
                "❓ 评审存疑事项（unknown 清单，自动收口检查会核对裁决状态）：\nunknown: 副作用落点不明"
                    .to_string(),
            parent_id: None,
            ctype: CommentType::System,
        })
        .unwrap();

    auto_accept_and_settle(&deps, sub1.id, &["对照成立".to_string()])
        .expect("auto_accept_and_settle 必须成功");

    assert_eq!(
        deps.store.get_issue(sub1.id).unwrap().status,
        IssueStatus::Done,
        "收货子单应落 done"
    );
    let comments = deps.store.list_comments(sub1.id).unwrap();
    let manifest = comments
        .iter()
        .find(|c| {
            c.ctype == CommentType::System && c.content.contains("存疑清单已随验收通过自动裁决")
        })
        .expect("收货后必须有销账显形 system 评论");
    assert!(
        !manifest
            .content
            .lines()
            .any(|l| l.trim().starts_with("unknown: ")),
        "显形评论不得携带 unknown: 行（否则自成为新待裁决批次）"
    );
    let issue = deps.store.get_issue(sub1.id).unwrap();
    assert!(
        nemesis_board::finish::pending_unknown_batches(&deps.store, std::slice::from_ref(&issue))
            .is_empty(),
        "done 定案后 unknown 批次必须已裁决（结构化投影清零）"
    );
}

// ---------- 锚点双检两臂：短路 FAIL / 全过进语义项 ----------
//
// 夹具刻意不带模型（moderator_loop 留空）：短路臂必须不触碰 LLM 照样闭环；
// 语义项在 loop 闸处诚实跳过（Ok(false)）。LLM 臂本体由 cluster-uat
// 端到端覆盖。

/// 全测试二进制统一的本地执行面默认 stub。双档语义对齐生产：本地 backend
/// **常在**（生产 gateway 装配期注册 GatewayLocalExecutor；测试二进制无
/// 装配点）。若不预置，默认本地档 FAIL→重派臂的终态取决于并行测试里谁
/// 恰好先注册过 spy（全局注册表竞态，实测两轮跑出不同失败集：evidence 族
/// InReview/InProgress 随机翻）。预置后「self 派发可受理」成为全二进制
/// 确定事实；fail_redispatch_to_self 的计数 spy 以同 id upsert 覆盖本
/// stub（行为超集：多记一笔），对其他测试零观感差。
static DEFAULT_LOCAL_BACKEND: std::sync::OnceLock<()> = std::sync::OnceLock::new();
fn ensure_default_local_backend() {
    DEFAULT_LOCAL_BACKEND.get_or_init(|| {
        struct DefaultLocalStub;
        impl nemesis_web::handlers::board::ExecutionBackend for DefaultLocalStub {
            fn id(&self) -> &str {
                "local"
            }

            fn declares(&self) -> Vec<nemesis_web::handlers::board::BackendCandidate> {
                vec![]
            }

            fn can_run(
                &self,
                req: &nemesis_web::handlers::board::DispatchRequest,
            ) -> Result<bool, String> {
                Ok(req.target.eq_ignore_ascii_case("self"))
            }

            fn max_inflight(&self, _node_id: &str) -> Option<u32> {
                None
            }

            fn supports_file_anchor(&self, _node_id: &str) -> bool {
                true
            }

            fn begin(
                &self,
                _req: &nemesis_web::handlers::board::DispatchRequest,
            ) -> Result<String, String> {
                Ok(format!("local-stub-{}", uuid::Uuid::new_v4()))
            }

            fn submit(
                &self,
                _task_id: &str,
                _req: nemesis_web::handlers::board::DispatchRequest,
            ) -> Result<nemesis_web::handlers::board::BackendAdmission, String> {
                Ok(nemesis_web::handlers::board::BackendAdmission {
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
        nemesis_web::handlers::board::register_execution_backend(std::sync::Arc::new(
            DefaultLocalStub,
        )
            as std::sync::Arc<dyn nemesis_web::handlers::board::ExecutionBackend>);
    });
}

/// 验收测试夹具：无 config.json（embedded defaults：auto_review=true、
/// max_redispatch=2、auto_accept=false、unlimited=false），workspace
/// 目录独立（锚点路径安全边界），Cluster 注入空 RpcClient 让重派发车。
pub(crate) fn review_deps(name: &str) -> (BoardReviewDeps, std::path::PathBuf) {
    review_deps_ex(name, true)
}

/// `seed_worker_nodes=false` = 注册表留空（d3 无候选回落等测试的前提就是
/// 「在线无他人」；其余测试默认 true 保持派发决策链可走通）。
fn review_deps_ex(name: &str, seed_worker_nodes: bool) -> (BoardReviewDeps, std::path::PathBuf) {
    ensure_default_local_backend();
    use nemesis_cluster::cluster::Cluster;
    use nemesis_cluster::types::ClusterConfig;

    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-review-anchors-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    store.ensure_default_channels().unwrap();

    let cluster = Arc::new(Cluster::new(ClusterConfig {
        node_id: "node-a".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: String::new(),
    }));
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    // （派发目标校验前置）：dispatch_issue_core 现在在解析
    // 失败处显式拒绝（「未知节点」），注册表为空会让派发/重派折戟。脚手架
    // 注册测试常用的 worker 节点（保持原测试意图：测派发决策链，不是测
    // 未注册目标容忍度）。
    if !seed_worker_nodes {
        let deps = BoardReviewDeps {
            store,
            workspace: workspace.clone(),
            home: dir,
            moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
            identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(
                cluster.clone(),
            )),
            cluster,
            estop: Arc::new(nemesis_agent::estop::EstopState::new()),
            estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
            selfcheck: SelfcheckRegistry::new(),
            playtest: crate::board::review::PlaytestRegistry::new(),
            #[cfg(feature = "security")]
            security_slot: None,
        };
        return (deps, workspace);
    }
    for id in ["node-b", "node-c", "node-d"] {
        // 地址必须逐节点独立：merge_real_node_info 的占位升级语义会把
        // 「同地址旧条目」当占位符移除（真注册表不变式），共用地址会让
        // 先注册的节点被后注册的依次顶掉。
        cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
            id: id.to_string(),
            name: format!("{id}-name"),
            address: format!("127.0.0.1:199{}", id.chars().last().unwrap()),
            rpc_port: 0,
            addresses: Vec::new(),
            role: nemesis_cluster::types::NodeRole::Worker,
            category: "development".to_string(),
            capabilities: Vec::new(),
            tags: Vec::new(),
            professions: Vec::new(),
            tier: None,
            agents: Vec::new(),
            runtime_backend: None,
            node_type: "agent".to_string(),
            build: String::new(),
            security_level: None,
        });
    }

    let deps = BoardReviewDeps {
        store,
        workspace: workspace.clone(),
        home: dir,
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };
    (deps, workspace)
}

/// 交付证据闸夹具：与 [`review_deps`] 同构，但
/// Cluster 走 `with_workspace`（生产路径）→ tasks.db 在场（deliveries
/// 记账可读写）。`Cluster::new` 的 task_db=None 内存态验证不了「交付记录
/// 在场 → PASS 放行」臂——缺失会退化成夹具缺 db 的巧合而非账本事实。
fn review_deps_taskdb(name: &str) -> (BoardReviewDeps, std::path::PathBuf) {
    ensure_default_local_backend();
    use nemesis_cluster::cluster::Cluster;
    use nemesis_cluster::types::ClusterConfig;

    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-review-taskdb-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let workspace = dir.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    store.ensure_default_channels().unwrap();

    let cluster = Arc::new(Cluster::with_workspace(
        ClusterConfig {
            node_id: "node-a".to_string(),
            bind_address: "127.0.0.1:0".to_string(),
            peers: vec![],
            node_name: String::new(),
        },
        workspace.clone(),
    ));
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
    assert!(
        cluster.task_db().is_some(),
        "with_workspace 必须带 tasks.db（生产路径）"
    );

    let deps = BoardReviewDeps {
        store,
        workspace: workspace.clone(),
        home: dir,
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };
    (deps, workspace)
}

/// 建一个 in_review 的待验收单并落 worker 交付汇报（验收输入）。
fn issue_in_review(
    store: &nemesis_board::BoardStore,
    title: &str,
    acceptance_criteria: &str,
    delivery: &str,
) -> nemesis_board::Issue {
    use nemesis_board::{Actor, CommentType, IssueStatus, NewComment, NewIssue};
    let reviewer = Actor::agent("node-a");
    let issue = store
        .create_issue(NewIssue {
            title: title.to_string(),
            description: String::new(),
            priority: 2,
            acceptance_criteria: Some(acceptance_criteria.to_string()),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    // backlog → in_progress → in_review（状态机两跳）。
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: Actor::agent("node-b"),
            content: delivery.to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();
    issue
}

/// [`issue_in_review`] 的无交付变体（挑战/循环检测族专用）：交付必须在
/// 派发行**之后**落库才是真实时序（见 [`add_worker_delivery`] 文档）——
/// 本变体只建单走状态机两跳，交付由调用方在 `insert_dispatch` 之后经
/// [`add_worker_delivery`] 补落。
fn issue_in_review_no_delivery(
    store: &nemesis_board::BoardStore,
    title: &str,
    acceptance_criteria: &str,
) -> nemesis_board::Issue {
    use nemesis_board::{Actor, IssueStatus, NewIssue};
    let reviewer = Actor::agent("node-a");
    let issue = store
        .create_issue(NewIssue {
            title: title.to_string(),
            description: String::new(),
            priority: 2,
            acceptance_criteria: Some(acceptance_criteria.to_string()),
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

/// worker 交付评论落库（挑战/循环检测族专用）。必须在 `insert_dispatch`
/// **之后**调用——真实时序是先有派发行再有交付回报；
/// `detect_challenge_block`/`detect_worker_loop_marker` 只认最新派发
/// （含）之后写入的评论（`created_at < dispatched_at` 严格裁旧轮），而
/// 时间戳是秒级：并行套件负载下「交付写在派发前」会随机跨秒被裁掉，
/// 挑战失检 → fall through 重派（测试假红，全量套件跑批实证）。
fn add_worker_delivery(store: &nemesis_board::BoardStore, issue_id: i64, delivery: &str) {
    use nemesis_board::{Actor, CommentType, NewComment};
    store
        .add_comment(NewComment {
            issue_id,
            author: Actor::agent("node-b"),
            content: delivery.to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();
}

/// 集群形态夹具（看板执行团队双档）：建单即钉 cluster 档（趁 backlog 窗口），
/// 再走 in_review 两跳——D3/W5/锚点/瞬态/p34 重派族全是集群节点派发场景，
/// 双档后不钉档 = 默认本地档（重派决策表不适用，本地臂回落 self）。
fn issue_in_review_cluster(
    store: &nemesis_board::BoardStore,
    title: &str,
    acceptance_criteria: &str,
    delivery: &str,
) -> nemesis_board::Issue {
    use nemesis_board::{Actor, IssueStatus};
    let reviewer = Actor::agent("node-a");
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: title.to_string(),
            priority: 2,
            acceptance_criteria: Some(acceptance_criteria.to_string()),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(
            issue.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &reviewer,
        )
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: Actor::agent("node-b"),
            content: delivery.to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    // 钉档后重取：create_issue 返回的结构体 execution=None（钉档只落库，
    // 不回填内存副本），直接返回会让调用方（pick_redispatch_target 读
    // 结构体字段解析生效档）吃到陈旧 None → 默认本地档（d3 族假红根因）。
    store.get_issue(issue.id).unwrap()
}

#[tokio::test]
async fn anchor_fail_short_circuits_llm_and_redispatches() {
    use nemesis_board::IssueStatus;

    let (deps, ws) = review_deps("anchor-fail");
    // 失败锚点用 re: 形态（交付文本不含该标志 → FAIL）。拓扑硬闸
    //拒绝远端目标 + file: 锚点派发，重派臂要真发车，
    // 锚点集必须对远端合法。
    let issue = issue_in_review_cluster(
        &deps.store,
        "锚点失败短路",
        "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );
    assert!(!ws.join("out").exists());
    // 一条已完结的历史派发（worker 回报后才有验收；round = 1-1 = 0 <
    // max_redispatch=2 → FAIL 走重派臂）。must be 终态——活跃派发会被
    // dispatch_issue_core 的重复派发闸拒绝。
    deps.store
        .insert_dispatch(
            "task-anchor-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-anchor-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("锚点短路 FAIL 必须闭环不报错");
    assert!(reviewed, "短路 FAIL 应完成评审闭环（非跳过）");

    // 明细评论落库：逐条差距条目可读（c：锚点短路输出恒带 criteria，
    // 差距评论为缺口清账条目形态——失败锚点原文在 G 条目行，实核明细在
    // 条目内联证据段）。
    let comments = deps.store.list_comments(issue.id).unwrap();
    let fail = comments
        .iter()
        .find(|c| c.content.contains("【评审差距】"))
        .expect("必须有锚点失败差距评论（短路产物）");
    assert!(
        fail.content
            .contains("[FAIL] [anchor] [CHECK] re:验收完成标志XYZ"),
        "差距须含失败锚点条目: {}",
        fail.content
    );
    assert!(
        fail.content.contains("证据：交付文本未命中"),
        "条目须带系统实核证据: {}",
        fail.content
    );
    // 短路 = 未触 LLM（loop 为空也没炸）且 FAIL 照常走重派臂发车。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress,
        "锚点 FAIL 语义 = ReviewVerdict::Fail，重派臂应发车（现场评论：{:?}）",
        deps.store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .map(|c| &c.content)
            .collect::<Vec<_>>()
    );
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 2);
}

// 回归锁（2026-11-05 ET 案例根修）：锚点短路输出是确定性 FAIL，
// 不得被 B2b 的 F6 强制臂合成取证请求拖进取证尝试——强制臂语义是
// 「锚点已过 + 语义评审仍嫌疑」，短路 = 锚点未过，不属强制臂射程。
// 旧行为下强制臂对短路输出合成请求 → 真机集群取证派发成功 → 单据
// ⏳ 悬挂取代首轮短路 FAIL 处置，转人工评论丢锚点明细。断言痕迹级：
// 取证即便失败兜底也不得留任何取证评论（单测 RpcClient 必败形态）。
#[tokio::test]
async fn anchor_fail_short_circuit_does_not_attempt_selfcheck() {
    use nemesis_board::IssueStatus;

    let (deps, _ws) = review_deps("anchor-fail-no-selfcheck");
    let issue = issue_in_review_cluster(
        &deps.store,
        "锚点短路不取证",
        "[CHECK] re:验收完成标志XYZ",
        "## 结论\n交付完成",
    );
    // 终态历史派发（round = 1-1 = 0 < max_redispatch=2 → FAIL 走重派臂；
    // 远端 worker + re: 锚点对拓扑硬闸合法）。
    deps.store
        .insert_dispatch(
            "task-anchor-ns-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch(
            "task-anchor-ns-1",
            nemesis_board::models::dispatch_state::DONE,
        )
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("锚点短路 FAIL 必须闭环不报错");
    assert!(reviewed, "短路 FAIL 应完成评审闭环（非跳过）");

    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments.iter().any(|c| {
            c.content.contains("验收暂缓")
                || c.content.contains("取证派发失败")
                || c.content.contains("取证请求")
        }),
        "锚点短路轮不得尝试取证: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // 短路 FAIL 照常走重派臂发车（与 anchor_fail_short_circuits_llm_and_redispatches 同断言）。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress,
        "锚点 FAIL 语义 = ReviewVerdict::Fail，重派臂应发车"
    );
}

#[tokio::test]
async fn anchor_pass_falls_through_to_semantic_gate() {
    use nemesis_board::IssueStatus;

    let (deps, ws) = review_deps("anchor-pass");
    std::fs::create_dir_all(ws.join("out")).unwrap();
    std::fs::write(ws.join("out").join("done.md"), "包含验收要点").unwrap();
    let issue = issue_in_review(
        &deps.store,
        "锚点全过进语义",
        "[CHECK] file:out/done.md contains:验收要点\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .unwrap();
    // 锚点全过 → 进 LLM 语义项；loop 未装配 → 诚实跳过（非短路闭环）。
    assert!(
        !reviewed,
        "锚点全过后应进语义项（loop 缺位 = Ok(false) 跳过，不是 Ok(true) 闭环）"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments.iter().any(|c| c.content.contains("逐条差距")),
        "锚点全过不得落失败差距评论"
    );
    // PASS 摘要评论（验收评论含锚点摘要，确定性审计痕迹）。
    let pass = comments
        .iter()
        .find(|c| c.content.contains("客观锚点检查通过"))
        .expect("锚点全过必须落 PASS 摘要评论");
    assert!(
        pass.content.contains("文件包含「验收要点」") && pass.content.contains("（2 条）"),
        "PASS 摘要须含 per-anchor 明细与计数: {}",
        pass.content
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "未短路未评审：状态不得被锚点层改动"
    );
}

// 任务卡回显不是交付（UAT 回归锁）：回显评论（含任务卡头）
// 即便锚点行剥离后，上轮失败明细引文散文里的裸词仍会二阶自命中——评审
// 取文本必须整条排除任务卡回显，回显 worker 诚实 FAIL 走重派臂。
#[tokio::test]
async fn task_card_echo_is_not_delivery_evidence_for_anchors() {
    use nemesis_board::IssueStatus;

    let (deps, _ws) = review_deps("card-echo");
    // 回显形态 = 重派任务卡原样抄回：验收标准引文（锚点行原文）+ 上轮
    // 失败明细引文（散文含裸 needle）。若回显未被排除，锚点行剥离后裸词
    // 仍命中 → 假 PASS；排除后 worker_report 为空 → 诚实 FAIL。
    let echo = "# 看板任务 NB-21\n\n## 标题\n回显探针 · 子任务1\n\n## 验收标准\n交付说明文本。\n[CHECK] re:回显探针NEEDLE9\n\n## 上轮验收意见（本次重派原因，必须针对性整改）\n客观锚点检查失败（确定性核验，未进入 AI 语义评审）：\n- ❌ `[CHECK] re:回显探针NEEDLE9`（交付文本正则）：交付文本未命中 /回显探针NEEDLE9/\n";
    let issue = issue_in_review(
        &deps.store,
        "任务卡回显不是交付",
        "[CHECK] re:回显探针NEEDLE9",
        echo,
    );
    // 终态历史派发（round = 1-1 = 0 < max_redispatch → FAIL 走重派臂）。
    deps.store
        .insert_dispatch(
            "task-echo-1",
            issue.id,
            "node-c",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-echo-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("回显评审必须闭环不报错");
    assert!(reviewed, "锚点 FAIL 短路应完成评审闭环");

    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("【评审差距】")),
        "回显不得满足锚点：必须落失败差距评论"
    );
    assert!(
        comments.iter().any(|c| c
            .content
            .contains("[FAIL] [anchor] [CHECK] re:回显探针NEEDLE9")),
        "失败评论须带锚点条目: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("客观锚点检查通过")),
        "回显二阶自命中被堵后不得出现 PASS 摘要"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress,
        "锚点 FAIL = 重派臂发车"
    );
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 2);
}

#[tokio::test]
async fn parent_anchor_fail_blocks_auto_close_without_llm() {
    use nemesis_board::IssueStatus;

    let (deps, _ws) = review_deps("parent-anchor-fail");
    // 父单收口臂要求 auto_close_parent=true（BoardFlagConfig 全字段
    // serde(default)，最小配置即可）。parent_remediation_max=0：本测钉
    // 「锚点 FAIL → 转人工」语义（默认开时带差距 FAIL 先走自动返工承接）。
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_close_parent":true,"review":{"parent_remediation_max":0}}}"#,
    )
    .unwrap();
    let parent = issue_in_review(
        &deps.store,
        "父单锚点失败短路",
        "[CHECK] file:reports/summary.md exists",
        "（父单验收输入=子单汇总）",
    );

    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(reviewed, "父单锚点短路 FAIL 应闭环");
    let comments = deps.store.list_comments(parent.id).unwrap();
    let fail = comments
        .iter()
        .find(|c| c.content.contains("逐条差距"))
        .expect("父单必须有锚点失败差距评论");
    assert!(
        fail.content
            .contains("[FAIL] [anchor] [CHECK] file:reports/summary.md exists"),
        "父单差距须含失败锚点条目: {}",
        fail.content
    );
    assert!(fail.content.contains("reports/summary.md"));
    // 父单不派发、无重派承接单位：FAIL = 转人工保持 in_review。
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview,
        "父单锚点 FAIL 转人工（不派发不重派）"
    );
}

#[tokio::test]
async fn parent_finish_gate_blocks_on_pending_unknown_then_admin_adjudication_proceeds() {
    // b ⑥：review_parent_issue 入口的 FINISH 谓词——子单存在未
    // 裁决 unknown → 阻塞收口 + 缺口评论（谓词在锚点//LLM 之前）；admin
    // 评论回应即裁决 → 谓词放行走既有链（本测用锚点 FAIL 短路保无 LLM）。
    use nemesis_board::{Actor, CommentType, IssueStatus, NewComment, NewIssue};

    let (deps, _ws) = review_deps("finish-gate-unknown");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_close_parent":true,"review":{"parent_remediation_max":0}}}"#,
    )
    .unwrap();
    let creator = Actor::agent("node-a");
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "收口闸父单".to_string(),
            acceptance_criteria: Some("[CHECK] file:reports/summary.md exists".to_string()),
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let child = deps
        .store
        .create_issue(NewIssue {
            title: "收口闸子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InReview, &creator)
        .unwrap();
    deps.store
        .transition_issue(child.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(child.id, IssueStatus::Done, &creator)
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: child.id,
            author: Actor::system("board-review"),
            content: "❓ 评审存疑事项（unknown 清单，自动收口检查会核对裁决状态）：\nunknown: 副作用落点不明".to_string(),
            parent_id: None,
            ctype: CommentType::System,
        })
        .unwrap();

    // 未裁决 unknown → FINISH 闸阻塞（谓词在 LLM 之前，确定性路径）。
    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(!reviewed, "未裁决 unknown 必须被 FINISH 闸阻塞");
    let comments = deps.store.list_comments(parent.id).unwrap();
    let gap = comments
        .iter()
        .find(|c| c.content.contains("FINISH 收口闸未满足"))
        .expect("必须有缺口评论");
    assert!(
        gap.content.contains("④ 存在未裁决 unknown 清单") && gap.content.contains("副作用落点不明"),
        "缺口评论必须列出未裁决清单: {}",
        gap.content
    );
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview,
        "闸只阻塞不改状态"
    );

    // admin 评论回应 = 裁决 → 谓词放行，锚点 FAIL 短路闭环（无 LLM）。
    deps.store
        .add_comment(NewComment {
            issue_id: child.id,
            author: Actor::admin("boss"),
            content: "已核实：副作用在沙盒内，裁决通过".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(reviewed, "裁决后评审链应闭环（锚点短路路径）");
    // 谓词已放行 → 不再补写缺口评论（此前那条保留）。
    let comments = deps.store.list_comments(parent.id).unwrap();
    assert_eq!(
        comments
            .iter()
            .filter(|c| c.content.contains("FINISH 收口闸未满足"))
            .count(),
        1,
        "裁决后不得新增缺口评论"
    );
}

#[tokio::test]
async fn parent_finish_gate_blocks_on_cancelled_child_with_gap_comment() {
    // 原 cancelled 范围缺口检查并入谓词（⑤ 条件）后语义不变：cancelled
    // 子单 → 不自动收口，且缺口评论显式列出（旧行为只打日志无评论）。
    use nemesis_board::{Actor, IssueStatus, NewIssue};

    let (deps, _ws) = review_deps("finish-gate-cancelled");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_close_parent":true}}"#,
    )
    .unwrap();
    let creator = Actor::agent("node-a");
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "缺口父单".to_string(),
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let done_child = deps
        .store
        .create_issue(NewIssue {
            title: "正常子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let gone_child = deps
        .store
        .create_issue(NewIssue {
            title: "取消子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InReview, &creator)
        .unwrap();
    deps.store
        .transition_issue(done_child.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(done_child.id, IssueStatus::Done, &creator)
        .unwrap();
    deps.store
        .transition_issue(gone_child.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(gone_child.id, IssueStatus::Cancelled, &creator)
        .unwrap();

    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(!reviewed, "cancelled 子单=范围缺口必须转人工");
    let comments = deps.store.list_comments(parent.id).unwrap();
    let gap = comments
        .iter()
        .find(|c| c.content.contains("FINISH 收口闸未满足"))
        .expect("cancelled 缺口必须有缺口评论");
    assert!(
        gap.content.contains("⑤ 子树存在 cancelled 缺口"),
        "缺口评论须标注 ⑤ 条件: {}",
        gap.content
    );
    assert!(
        gap.content.contains(&gone_child.number),
        "缺口评论须列出取消子单编号: {}",
        gap.content
    );
}

#[tokio::test]
async fn malicious_anchor_falls_back_with_warning_comment() {
    use nemesis_board::IssueStatus;

    // 路径形态不安全的锚点行（`..` 穿越）= 解析期拒绝 → 回落语义
    // 项 + 系统告警评论，不短路 FAIL（标准自身的毛病不惩罚执行者）。剩余
    // 合法锚点全过 → 进语义项；loop 缺位 → 诚实跳过。
    let (deps, ws) = review_deps("anchor-malicious");
    std::fs::create_dir_all(ws.join("out")).unwrap();
    std::fs::write(ws.join("out").join("ok.md"), "ok").unwrap();
    let issue = issue_in_review(
        &deps.store,
        "恶意锚点回落语义",
        "[CHECK] file:../outside.txt exists\n[CHECK] file:out/ok.md exists",
        "交付完成",
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .unwrap();
    assert!(
        !reviewed,
        "不安全行被剥离后剩余合法锚点全过 → 进语义项（loop 缺位跳过）"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let warn = comments
        .iter()
        .find(|c| c.content.contains("不安全/非法锚点行"))
        .expect("必须有锚点告警评论（T2-3）");
    assert!(
        warn.content.contains("../outside.txt"),
        "告警须含被拒锚点原文: {}",
        warn.content
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("逐条差距")),
        "不安全锚点不得短路 FAIL（回落语义，非执行者责任）"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "状态不得被锚点层改动"
    );
}

#[tokio::test]
async fn parent_malicious_anchor_warns_without_fail() {
    use nemesis_board::IssueStatus;

    // 父单同款（横向对称）：不安全锚点行 → 告警评论 + 不短路 FAIL。
    let (deps, ws) = review_deps("parent-anchor-malicious");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_close_parent":true}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(ws.join("reports")).unwrap();
    std::fs::write(ws.join("reports").join("summary.md"), "汇总完成").unwrap();
    let parent = issue_in_review(
        &deps.store,
        "父单恶意锚点回落语义",
        "[CHECK] file:C:\\Windows\\system32\\config exists\n[CHECK] file:reports/summary.md exists",
        "（父单验收输入=子单汇总）",
    );

    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(!reviewed, "剩余合法锚点全过 → 进语义项（loop 缺位跳过）");
    let comments = deps.store.list_comments(parent.id).unwrap();
    let warn = comments
        .iter()
        .find(|c| c.content.contains("不安全/非法锚点行"))
        .expect("父单必须有锚点告警评论");
    assert!(warn.content.contains("C:\\Windows"));
    assert!(
        !comments.iter().any(|c| c.content.contains("逐条差距")),
        "父单不安全锚点不得短路 FAIL"
    );
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview
    );
}

#[tokio::test]
async fn parent_anchor_pass_falls_through_to_semantic_gate() {
    use nemesis_board::IssueStatus;

    let (deps, ws) = review_deps("parent-anchor-pass");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_close_parent":true}}"#,
    )
    .unwrap();
    std::fs::create_dir_all(ws.join("reports")).unwrap();
    std::fs::write(ws.join("reports").join("summary.md"), "汇总完成").unwrap();
    let parent = issue_in_review(
        &deps.store,
        "父单锚点全过进语义",
        "[CHECK] file:reports/summary.md exists",
        "（父单验收输入=子单汇总）",
    );

    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    // 锚点全过 → 进 LLM 语义项；loop 缺位 → 诚实跳过，保持 in_review。
    assert!(!reviewed, "父单锚点全过后应进语义项（loop 缺位跳过）");
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview
    );
    let comments = deps.store.list_comments(parent.id).unwrap();
    assert!(
        !comments.iter().any(|c| c.content.contains("逐条差距")),
        "父单锚点全过不得落失败差距评论"
    );
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("客观锚点检查通过")),
        "父单锚点全过必须落 PASS 摘要评论"
    );
}

// ---------------------------------------------------------------------------
// 全自动流转：工具模式 / 换节点重派 / 预算保险丝 / 取证
// 提示词与路由表 / estop 三态停车 / 项目收口落盘
// ---------------------------------------------------------------------------

// ----------：pick_review_tool_mode 决策表 ----------

#[test]
fn b2a_tool_mode_only_for_local_worker_with_multi_turns() {
    // 本机 worker + 轮数 >1 → 只读取证（全只读白名单）。
    assert_eq!(
        pick_review_tool_mode(Some("node-a"), "node-a", 3),
        ReviewToolMode::ReadOnly { max_turns: 3 }
    );
    // 远端 worker → EvidenceOnly（evidence-on-demand）：交付
    // 档案已由系统合并到本机（board-projects/<项目>），档案围栏工具按
    // 单号解析档案根读到的就是本次交付——旧「工件不在本机一律纯文本」
    // 的张冠李戴顾虑对档案根工具不成立。
    assert_eq!(
        pick_review_tool_mode(Some("node-b"), "node-a", 3),
        ReviewToolMode::EvidenceOnly { max_turns: 3 }
    );
    // 无派发历史（如人工转入 in_review）→ 纯文本（零派发=零档案合并
    // 记录，档案工具无输入，保持历史形态）。
    assert_eq!(
        pick_review_tool_mode(None, "node-a", 3),
        ReviewToolMode::NoTools
    );
    // max_turns=1：与历史行为字节等价（预算不达标恒 NoTools）。
    assert_eq!(
        pick_review_tool_mode(Some("node-a"), "node-a", 1),
        ReviewToolMode::NoTools
    );
    assert_eq!(
        pick_review_tool_mode(Some("node-b"), "node-a", 1),
        ReviewToolMode::NoTools
    );
    // max_turns=0 = 不限取证轮数（预算耗尽根）：本机
    // worker 开只读取证，u32::MAX 为 DetachedOpts 层「实践不限」哨兵
    //（DetachedOpts 的 0 = 回落主配置默认，不能直传）。
    assert_eq!(
        pick_review_tool_mode(Some("node-a"), "node-a", 0),
        ReviewToolMode::ReadOnly {
            max_turns: u32::MAX
        }
    );
    // 不限档不改拓扑分流：远端 worker → EvidenceOnly 不限；无派发历史
    // 仍纯文本。
    assert_eq!(
        pick_review_tool_mode(Some("node-b"), "node-a", 0),
        ReviewToolMode::EvidenceOnly {
            max_turns: u32::MAX
        }
    );
    assert_eq!(
        pick_review_tool_mode(None, "node-a", 0),
        ReviewToolMode::NoTools
    );
    // 双档混源（根修）：本地档接收者词（self / expert:<slug>）工件就在
    // 本机项目目录工作树 → 与本机节点同臂 ReadOnly（此前落 EvidenceOnly，
    // 评审员缺 list_dir/grep/read_file 探索面 + 无变更集清单注入，视野系统性
    // 窄于集群单）。
    assert_eq!(
        pick_review_tool_mode(Some("self"), "node-a", 3),
        ReviewToolMode::ReadOnly { max_turns: 3 }
    );
    assert_eq!(
        pick_review_tool_mode(Some("expert:cpp"), "node-a", 3),
        ReviewToolMode::ReadOnly { max_turns: 3 }
    );
    assert_eq!(
        pick_review_tool_mode(Some("expert:cpp"), "node-a", 0),
        ReviewToolMode::ReadOnly {
            max_turns: u32::MAX
        }
    );
}

// ----------：评审预算感知注入块 ----------

#[test]
fn review_budget_block_matches_tool_mode() {
    // 纯文本单轮：明确「只有这一轮」+ UNSURE 兜底纪律。
    let no_tools = render_review_budget_block(ReviewToolMode::NoTools);
    assert!(no_tools.contains("只有这一轮"), "{no_tools}");
    assert!(no_tools.contains("UNSURE"), "{no_tools}");
    assert!(no_tools.contains("严禁"), "{no_tools}");

    // 有限预算：轮数数字在场 + 收敛纪律。
    let limited = render_review_budget_block(ReviewToolMode::ReadOnly { max_turns: 5 });
    assert!(limited.contains("5 轮"), "{limited}");
    assert!(limited.contains("UNSURE"), "{limited}");
    assert!(limited.contains("只读工具"), "{limited}");

    // 不限哨兵（cfg 0=不限 → u32::MAX）：轮数不限但不许为取证而取证。
    let unlimited = render_review_budget_block(ReviewToolMode::ReadOnly {
        max_turns: u32::MAX,
    });
    assert!(unlimited.contains("轮数不限"), "{unlimited}");
    assert!(unlimited.contains("UNSURE"), "{unlimited}");
    assert!(!unlimited.contains("轮**"), "{unlimited}");

    // EvidenceOnly（evidence-on-demand）：档案取证工具名在场（远端评审员
    // 的取证通路就是它）+ 有限/不限两形态预算纪律。
    let evidence = render_review_budget_block(ReviewToolMode::EvidenceOnly { max_turns: 4 });
    assert!(evidence.contains("board_evidence_read"), "{evidence}");
    assert!(evidence.contains("4 轮"), "{evidence}");
    assert!(evidence.contains("UNSURE"), "{evidence}");
    let evidence_unlimited = render_review_budget_block(ReviewToolMode::EvidenceOnly {
        max_turns: u32::MAX,
    });
    assert!(
        evidence_unlimited.contains("board_evidence_read")
            && evidence_unlimited.contains("轮数不限"),
        "{evidence_unlimited}"
    );

    // 四臂都不泄漏「猜测 PASS」的口子（纪律底线恒在场）。
    for (name, block) in [
        ("no_tools", &no_tools),
        ("limited", &limited),
        ("unlimited", &unlimited),
        ("evidence", &evidence),
        ("evidence_unlimited", &evidence_unlimited),
    ] {
        assert!(
            block.contains("UNSURE") && block.contains("严禁"),
            "{name} 臂必须有 UNSURE + 严禁纪律: {block}"
        );
    }
}

// ---------- evidence-on-demand：未附内容注记两臂 ----------

#[test]
fn unattached_note_gives_tool_pointer_only_when_available() {
    // 有工具（ReadOnly/EvidenceOnly）：指路 board_evidence_read + 参数形态。
    let with_tool = render_unattached_note(3, true);
    assert!(with_tool.contains("3 个文件未附内容"), "{with_tool}");
    assert!(with_tool.contains("board_evidence_read"), "{with_tool}");
    assert!(with_tool.contains("offset/limit"), "{with_tool}");
    // NoTools：保持历史形态（「未附内容」子串是注入块测试的钉子），
    // 不许提工具（没工具还指路=误导）。
    let no_tool = render_unattached_note(2, false);
    assert!(no_tool.contains("未附内容"), "{no_tool}");
    assert!(!no_tool.contains("board_evidence_read"), "{no_tool}");
}

// ----------：pick_redispatch_target 决策表 ----------

/// 给 issue 落一条已完结派发行（历史链构造件）。
fn seed_dispatch(store: &nemesis_board::BoardStore, task: &str, issue_id: i64, worker: &str) {
    store
        .insert_dispatch(
            task,
            issue_id,
            worker,
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    store
        .finish_dispatch(task, nemesis_board::models::dispatch_state::DONE)
        .unwrap();
}

#[tokio::test]
async fn d3_no_history_is_honest_error() {
    let (deps, _ws) = review_deps("d3-no-history");
    let issue = issue_in_review(&deps.store, "无历史", "", "交付");
    let err = pick_redispatch_target(&deps, &issue, &[]).expect_err("无历史派发必须诚实报错");
    assert!(err.contains("无历史派发记录"), "got: {err}");
}

#[tokio::test]
async fn d3_single_dispatch_stays_same_worker() {
    let (deps, _ws) = review_deps("d3-single");
    let issue = issue_in_review_cluster(&deps.store, "首败", "", "交付");
    seed_dispatch(&deps.store, "t-d3-1", issue.id, "node-b");
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    let choice = pick_redispatch_target(&deps, &issue, &dispatches).unwrap();
    assert_eq!(choice, RedispatchTargetChoice::Same("node-b".to_string()));
    assert!(!choice.is_switch());
}

#[tokio::test]
async fn d3_two_consecutive_same_switches_to_unused_ranked_peer() {
    let (deps, _ws) = review_deps("d3-switch");
    // 注入一个在线 worker 节点（handle_discovered_node 置 Online；rpc_port=0
    // 会被闸拒绝，必须给非零端口）。
    deps.cluster.handle_discovered_node(
        "node-b",
        "Node-B",
        vec!["127.0.0.1".to_string()],
        19001,
        "worker",
        "development",
        vec![],
        vec![],
        "standard",
    );
    let issue = issue_in_review_cluster(&deps.store, "连败换人", "", "交付");
    seed_dispatch(&deps.store, "t-d3-2", issue.id, "node-c");
    seed_dispatch(&deps.store, "t-d3-3", issue.id, "node-c");
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    let choice = pick_redispatch_target(&deps, &issue, &dispatches).unwrap();
    assert_eq!(choice, RedispatchTargetChoice::Switch("node-b".to_string()));
    assert!(choice.is_switch(), "连续 ≥2 次同 worker 必须换节点");
}

#[tokio::test]
async fn d3_two_consecutive_same_without_candidates_falls_back() {
    let (deps, _ws) = review_deps_ex("d3-fallback", false);
    // 不注入任何在线节点：历史 worker 已是唯一选择 → 回落 Same（WARN 留痕，
    // 不阻塞流程）。
    let issue = issue_in_review_cluster(&deps.store, "连败无候选", "", "交付");
    seed_dispatch(&deps.store, "t-d3-4", issue.id, "node-b");
    seed_dispatch(&deps.store, "t-d3-5", issue.id, "node-b");
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    let choice = pick_redispatch_target(&deps, &issue, &dispatches).unwrap();
    assert_eq!(choice, RedispatchTargetChoice::Same("node-b".to_string()));
    // 历史有 node-b/node-c 混派但在线无他人 → 仍回落尾部 worker。
    seed_dispatch(&deps.store, "t-d3-6", issue.id, "node-c");
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    let choice = pick_redispatch_target(&deps, &issue, &dispatches).unwrap();
    assert_eq!(choice, RedispatchTargetChoice::Same("node-c".to_string()));
}

#[tokio::test]
async fn d3_switch_skips_historically_used_workers() {
    let (deps, _ws) = review_deps("d3-skip-used");
    // 两个在线 worker：node-b 已用过，次优必须跳到 node-c。
    for (id, port) in [("node-b", 19002u16), ("node-c", 19003u16)] {
        deps.cluster.handle_discovered_node(
            id,
            id,
            vec!["127.0.0.1".to_string()],
            port,
            "worker",
            "development",
            vec![],
            vec![],
            "standard",
        );
    }
    let issue = issue_in_review_cluster(&deps.store, "跳过用过节点", "", "交付");
    seed_dispatch(&deps.store, "t-d3-7", issue.id, "node-b");
    seed_dispatch(&deps.store, "t-d3-8", issue.id, "node-b");
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    let choice = pick_redispatch_target(&deps, &issue, &dispatches).unwrap();
    assert_eq!(choice, RedispatchTargetChoice::Switch("node-c".to_string()));
}

/// file: 锚点单的换节点死锁回归锁（实证）：即使有匹配的
/// 在线远端 worker，连续 ≥2 次同 worker 也必须回落 Same（拓扑约束——远端
/// 候选全被 rank_dispatch_candidates 过滤，Switch 产物必被派发拓扑闸拒绝
/// 成死锁停车），且不得误伤无锚点单的换节点面。
#[tokio::test]
async fn d3_file_anchor_issue_stays_same_despite_online_peers() {
    let (deps, _ws) = review_deps("d3-file-anchor");
    // 在线 worker 存在（旧代码此时会 Switch 出非法远端目标 → 死锁）。
    deps.cluster.handle_discovered_node(
        "node-b",
        "Node-B",
        vec!["127.0.0.1".to_string()],
        19004,
        "worker",
        "development",
        vec![],
        vec![],
        "standard",
    );
    let issue = issue_in_review_cluster(
        &deps.store,
        "拓扑受限单",
        "[CHECK] file:deliverables/spec.md exists",
        "交付",
    );
    seed_dispatch(&deps.store, "t-d3-9", issue.id, "node-c");
    seed_dispatch(&deps.store, "t-d3-10", issue.id, "node-c");
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    let choice = pick_redispatch_target(&deps, &issue, &dispatches).unwrap();
    assert_eq!(
        choice,
        RedispatchTargetChoice::Same("node-c".to_string()),
        "file: 锚点单必须维持本节点重派，不得 Switch 远端"
    );
    assert!(!choice.is_switch());
}

// ----------：重派决策量化（worker × 任务类型指纹三档）----------
//
// 纯逻辑（分桶/三档边界/稳定分区）与记账幂等在 nemesis-board
// `fingerprint` 模块单测；此处钉决策表接入的行为面：成功率改变换节点
// 人选 / 评论带档位可审计 / 开关默认关行为与现状字节一致 / 样本不足
// neutral 不插队。双节点真流挂账 cluster-uat（主会话跑）。

/// 夹具：node-c 连败 2 轮（锚点短路 FAIL 标准形态）+ 在线候选
/// node-b/node-d（字典序 b 在前 = 无加权时必选 b）；指纹按同款
/// task_type_of 算出（无标签 → 标题分桶，与评审侧记账同一真相源）。
fn p34_deps(name: &str, title: &str) -> (BoardReviewDeps, nemesis_board::Issue, String) {
    let (deps, _ws) = review_deps(name);
    for (id, port) in [("node-b", 19012u16), ("node-d", 19014u16)] {
        deps.cluster.handle_discovered_node(
            id,
            id,
            vec!["127.0.0.1".to_string()],
            port,
            "worker",
            "development",
            vec![],
            vec![],
            "standard",
        );
    }
    let issue = issue_in_review_cluster(&deps.store, title, W5_FAIL_AC, W5_FAIL_DELIVERY);
    seed_dispatch(&deps.store, &format!("t-{name}-1"), issue.id, "node-c");
    seed_dispatch(&deps.store, &format!("t-{name}-2"), issue.id, "node-c");
    let task_type = nemesis_board::task_type_of(title, &[]);
    (deps, issue, task_type)
}

#[tokio::test]
async fn p34_fingerprint_prefers_higher_success_rate_and_audits_tier() {
    let (deps, issue, task_type) = p34_deps("p34-prefer", "p34 量化选人标题甲");
    // node-d prefer（3/3）、node-b avoid（0/3）——无加权时字典序 b 在前必选 b。
    for (i, t) in ["a", "b", "c"].iter().enumerate() {
        deps.store
            .record_fingerprint_outcome("node-d", &task_type, &format!("t-p34-pd-{i}-{t}"), true)
            .unwrap();
    }
    for (i, t) in ["a", "b", "c"].iter().enumerate() {
        deps.store
            .record_fingerprint_outcome("node-b", &task_type, &format!("t-p34-pb-{i}-{t}"), false)
            .unwrap();
    }
    write_board_cfg(
        &deps.home,
        serde_json::json!({ "fingerprint_weighting": true, "max_redispatch": 5 }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("加权换节点闭环");
    assert!(reviewed);

    let comments = deps.store.list_comments(issue.id).unwrap();
    let sw = comments
        .iter()
        .find(|c| c.content.contains("换节点执行"))
        .expect("🔁 换节点评论在场");
    assert!(
        sw.content.contains("→ node-d"),
        "prefer 者被优先选中（非字典序首位 b）: {}",
        sw.content
    );
    assert!(
        sw.content.contains("档位 prefer，成功率 3/3"),
        "决策评论带档位留痕: {}",
        sw.content
    );
    // 发车记账落到新 worker（第 3 条派发 = node-d）。
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    assert_eq!(dispatches.len(), 3);
    assert_eq!(dispatches.last().unwrap().worker_id, "node-d");
    // 本轮评审的 FAIL 也按同一 task_type 记到本轮执行者 node-c 头上
    // （记账写点 = 评审定案，与决策消费同源）。
    assert_eq!(
        deps.store.worker_fingerprint("node-c", &task_type).unwrap(),
        Some((0, 1)),
        "评审 FAIL 记账落到本轮执行 worker"
    );
}

#[tokio::test]
async fn p34_flag_off_keeps_legacy_pick_and_comment() {
    let (deps, issue, task_type) = p34_deps("p34-off", "p34 开关关标题乙");
    // 明明 node-b 全败、node-d 全成——开关关时不看指纹，匹配器字典序优先。
    for (i, t) in ["a", "b", "c"].iter().enumerate() {
        deps.store
            .record_fingerprint_outcome("node-b", &task_type, &format!("t-p34-ob-{i}-{t}"), false)
            .unwrap();
    }
    for (i, t) in ["a", "b", "c"].iter().enumerate() {
        deps.store
            .record_fingerprint_outcome("node-d", &task_type, &format!("t-p34-od-{i}-{t}"), true)
            .unwrap();
    }
    // 不写 fingerprint_weighting（serde 默认 false）。
    write_board_cfg(&deps.home, serde_json::json!({ "max_redispatch": 5 }));

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("开关关闭环");
    assert!(reviewed);

    let comments = deps.store.list_comments(issue.id).unwrap();
    let sw = comments
        .iter()
        .find(|c| c.content.contains("换节点执行"))
        .expect("🔁 换节点评论在场");
    assert!(
        sw.content.contains("→ node-b") && !sw.content.contains("node-d"),
        "开关关 = 匹配器原始序（现状行为字节一致）: {}",
        sw.content
    );
    assert!(
        !sw.content.contains("档位"),
        "开关关不带档位注记: {}",
        sw.content
    );
}

#[tokio::test]
async fn p34_sample_starved_high_rate_stays_neutral() {
    let (deps, issue, task_type) = p34_deps("p34-neutral", "p34 样本不足标题丙");
    // node-d 2/2（成功率 1.0 但样本 <3 = neutral）——若样本闸失效它会被
    // 当 prefer 插队到 node-b 前；neutral 下保持匹配器原序选 node-b。
    deps.store
        .record_fingerprint_outcome("node-d", &task_type, "t-p34-nd-1", true)
        .unwrap();
    deps.store
        .record_fingerprint_outcome("node-d", &task_type, "t-p34-nd-2", true)
        .unwrap();
    write_board_cfg(
        &deps.home,
        serde_json::json!({ "fingerprint_weighting": true, "max_redispatch": 5 }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("样本不足闭环");
    assert!(reviewed);

    let comments = deps.store.list_comments(issue.id).unwrap();
    let sw = comments
        .iter()
        .find(|c| c.content.contains("换节点执行"))
        .expect("🔁 换节点评论在场");
    assert!(
        sw.content.contains("→ node-b"),
        "样本 <3 = neutral 不插队: {}",
        sw.content
    );
    // node-b 无任何指纹记录 → 注记诚实注明无历史样本（不虚构 0/0）。
    assert!(
        sw.content.contains("（档位 neutral（无历史样本））"),
        "无样本注记诚实: {}",
        sw.content
    );
    assert_eq!(
        deps.store
            .list_dispatches(issue.id)
            .unwrap()
            .last()
            .unwrap()
            .worker_id,
        "node-b"
    );
}

// ----------：budget_breach 三维矩阵 ----------

#[tokio::test]
async fn e1_subissue_cap_dimension() {
    let (deps, _ws) = review_deps("e1-subs");
    let creator = nemesis_board::Actor::agent("node-a");
    let parent = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "预算父单".to_string(),
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    for i in 0..3 {
        deps.store
            .create_issue(nemesis_board::NewIssue {
                title: format!("子{i}"),
                creator: creator.clone(),
                parent_issue_id: Some(parent.id),
                ..Default::default()
            })
            .unwrap();
    }

    // 上限 2 < 3 个子单 → 超限，文案带维度名与数值。
    let mut cfg = nemesis_config::BoardFlagConfig::default();
    cfg.budget.max_subissues_per_parent = 2;
    let breach = budget_breach(&deps, &parent, &cfg).expect("3 子单超上限 2 必须报超支");
    assert!(
        breach.contains("max_subissues_per_parent") && breach.contains('3'),
        "got: {breach}"
    );
    // 上限 3（不大于）与 0（该维关闭）→ 不超。
    cfg.budget.max_subissues_per_parent = 3;
    assert!(budget_breach(&deps, &parent, &cfg).is_none());
    cfg.budget.max_subissues_per_parent = 0;
    assert!(budget_breach(&deps, &parent, &cfg).is_none());
}

#[tokio::test]
async fn e1_total_dispatch_dimension_counts_whole_chain() {
    let (deps, _ws) = review_deps("e1-dispatches");
    let creator = nemesis_board::Actor::agent("node-a");
    let parent = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "派发预算父单".to_string(),
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let child = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "派发预算子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    // 全链 = 父 2 + 子 1 = 3 行（从子单视角查也应聚合到根链）。
    seed_dispatch(&deps.store, "t-e1-1", parent.id, "node-b");
    seed_dispatch(&deps.store, "t-e1-2", parent.id, "node-b");
    seed_dispatch(&deps.store, "t-e1-3", child.id, "node-c");

    let mut cfg = nemesis_config::BoardFlagConfig::default();
    cfg.budget.max_total_redispatch = 2;
    let breach = budget_breach(&deps, &child, &cfg).expect("全链 3 次超上限 2 必须报超支");
    assert!(
        breach.contains("max_total_redispatch") && breach.contains('3'),
        "got: {breach}"
    );
    // 恰好 3 = 上限（只拦 >）→ 不超；0 = 关闭。
    cfg.budget.max_total_redispatch = 3;
    assert!(budget_breach(&deps, &child, &cfg).is_none());
    cfg.budget.max_total_redispatch = 0;
    assert!(budget_breach(&deps, &child, &cfg).is_none());
}

#[tokio::test]
async fn e1_wall_clock_dimension_and_saturating_arithmetic() {
    let (deps, _ws) = review_deps("e1-wallclock");
    let issue = issue_in_review(&deps.store, "墙钟预算", "", "交付");

    let mut cfg = nemesis_config::BoardFlagConfig::default();
    // 0 = 关闭（无论存活多久）。
    cfg.budget.wall_clock_budget_secs = 0;
    assert!(budget_breach(&deps, &issue, &cfg).is_none());
    // u64::MAX 秒 × 1000 ms 的 saturating_mul 不得 panic/溢出成负数。
    cfg.budget.wall_clock_budget_secs = u64::MAX;
    assert!(
        budget_breach(&deps, &issue, &cfg).is_none(),
        "刚建的单不可能超 u64::MAX 秒"
    );
    // 单位回归锁：created_at 是 store::now() 的 unix 秒，曾直接从
    // 毫秒 now 里减——差值恒带 ~1.77e12 ms 偏移，1h 预算对刚建的单也
    // 即刻误报超支。真实单位语义下新单不得报 1h 墙钟超支。
    cfg.budget.wall_clock_budget_secs = 3600;
    assert!(
        budget_breach(&deps, &issue, &cfg).is_none(),
        "刚建的单不得报 1h 墙钟超支（created_at 秒/毫秒单位混用回归）"
    );
    // 1 秒预算：等过线 → 超限（文案带秒数）。
    cfg.budget.wall_clock_budget_secs = 1;
    std::thread::sleep(std::time::Duration::from_millis(1200));
    let breach = budget_breach(&deps, &issue, &cfg).expect("存活 >1s 必须报墙钟超支");
    assert!(breach.contains("wall_clock_budget_secs"), "got: {breach}");
}

// ----------：SelfcheckRegistry 路由表 + 取证提示词 ----------

#[test]
fn selfcheck_registry_routes_task_to_issue() {
    let reg = SelfcheckRegistry::new();
    assert!(!reg.has_inflight(7), "空表不得报在途");
    reg.register("task-x".to_string(), 7, "node-a");
    assert!(reg.has_inflight(7));
    assert!(!reg.has_inflight(8), "在途判定按 issue_id 精确匹配");
    assert_eq!(reg.take("task-x"), Some(7), "take 应路由到 issue 7");
    assert_eq!(
        reg.take("task-x"),
        None,
        "take 必须消费掉条目（防重复二段验收）"
    );
    assert!(!reg.has_inflight(7), "消费后不得再报在途");
}

#[test]
fn selfcheck_prompt_carries_marker_request_and_ac() {
    use nemesis_board::NewIssue;
    let store = nemesis_board::BoardStore::open(
        &std::env::temp_dir().join(format!("nb-selfcheck-prompt-{}", std::process::id())),
        "NB",
    )
    .unwrap();
    let issue = store
        .create_issue(NewIssue {
            title: "取证提示词".to_string(),
            acceptance_criteria: Some("1. 输出 hello".to_string()),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    let prompt = build_selfcheck_prompt(&issue, "请贴出 run.md 全文与执行日志尾部");
    assert!(
        prompt.contains("[取证请求 board_selfcheck:"),
        "marker 必须在: {prompt}"
    );
    assert!(prompt.contains(&issue.number.to_string()));
    assert!(
        prompt.contains("请贴出 run.md 全文与执行日志尾部"),
        "取证指令必须透传"
    );
    assert!(
        prompt.contains("1. 输出 hello"),
        "验收标准必须随行（对照取证）"
    );
    assert!(
        prompt.contains("不要下验收结论"),
        "执行 worker 不得越权下结论"
    );
    // 契约更新（根修）：store 创建时自动生成 AC——
    // 「无 AC」单如今带推导判据，取证 prompt 直接拿它当对照。
    let bare = store
        .create_issue(NewIssue {
            title: "无 AC".to_string(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    let prompt = build_selfcheck_prompt(&bare, "贴日志");
    assert!(
        prompt.contains("（系统自动生成）") && prompt.contains("目标已达成并验证"),
        "创建时生成的 AC 必须随取证 prompt 下发: {prompt}"
    );
    // 真·AC 缺失（存量单形态）仍诚实占位。
    let mut legacy = bare.clone();
    legacy.acceptance_criteria = None;
    let prompt = build_selfcheck_prompt(&legacy, "贴日志");
    assert!(
        prompt.contains("（未提供）"),
        "存量缺 AC 必须占位: {prompt}"
    );
    let _ = std::fs::remove_dir_all(
        std::env::temp_dir().join(format!("nb-selfcheck-prompt-{}", std::process::id())),
    );
}

// ---------- estop：三态停车（Issue / Project 维度入队） ----------

#[tokio::test]
async fn estop_parks_issue_review_with_kind() {
    let (deps, _ws) = review_deps("estop-issue");
    let issue = issue_in_review(&deps.store, "急停停车", "", "交付");
    deps.estop.trigger();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .unwrap();
    assert!(!reviewed, "estop 冻结中不得评审");
    let parked = deps.estop_parked.lock().unwrap().clone();
    assert_eq!(
        parked,
        vec![(ParkedKind::Issue, issue.id)],
        "停车队列必须带 Issue 维度供 release watcher 路由: {parked:?}"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("estop 急停中")),
        "冻结必须落留痕评论"
    );
}

// BUG-20261113-125 回归锁：发车前检查点③停车（评审 LLM 在飞窗口急停）
// 不得落「redispatch」决策审计——审计只在实际派发成功后落。此前发车前
// 已落记录，master 重启后 estop_parked 内存队列丢失 → replay_stuck_reviews
// → review_already_concluded 把这条记录当「已定案」跳过重放，单据永卡
// in_review 无自愈。
#[tokio::test]
async fn estop_park_at_redispatch_checkpoint_records_no_redispatch_audit() {
    let (deps, _ws) = review_deps("estop-redispatch-checkpoint3");
    let issue = delivered_issue(&deps.store, "检查点③停车", "t-estop-c3");
    let estop = deps.estop.clone();
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([Ok(review_json(
                "FAIL",
                "输出缺运行证明",
            ))])),
            fallback: String::new(),
            // 评审 LLM 调用瞬间拉闸——模拟「评审在飞窗口触发急停」，在途
            // 轮次走到 FAIL 重派臂的发车前检查点③停车。
            on_call: Some(Box::new(move || estop.trigger())),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .unwrap();
    assert!(!reviewed, "检查点③停车轮次不得继续发车");
    let parked = deps.estop_parked.lock().unwrap().clone();
    assert_eq!(
        parked,
        vec![(ParkedKind::Issue, issue.id)],
        "必须停在检查点③（Issue 维度入队）: {parked:?}"
    );
    // ❌ 差距评论照常落（决策已出、评论在发车前）。
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("❌ agent 验收未通过")),
        "FAIL 差距评论必须已落"
    );
    // 核心断言：本单不得有任何 auto_decide 审计行——检查点③停车是
    // 瞬时态不是终局决策，重启后必须可重放。
    let decides: Vec<_> = deps
        .store
        .list_activity(issue.id)
        .unwrap()
        .into_iter()
        .filter(|a| a.action == "auto_decide")
        .collect();
    assert!(
        decides.is_empty(),
        "检查点③停车不得落任何决策审计行（发车前记录=重放守卫误判已定案的根因）: {decides:?}"
    );
}

#[tokio::test]
async fn estop_parks_project_review_with_kind() {
    let (deps, _ws) = review_deps("estop-project");
    let pid = deps
        .store
        .create_project(
            "急停项目",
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
    deps.estop.trigger();

    let reviewed = review_project_completion(&deps, pid).await.unwrap();
    assert!(!reviewed, "estop 冻结中不得做项目收口评审");
    let parked = deps.estop_parked.lock().unwrap().clone();
    assert_eq!(
        parked,
        vec![(ParkedKind::Project, pid)],
        "项目收口停车必须带 Project 维度: {parked:?}"
    );
}

// BUG-6 回归锁：停车去重键必须是 (kind, issue_id) 而非裸
// issue_id——同一单先走子单评审停车（Issue）、后走父单收口停车（Parent）
// 时，后者不得被前者吞号（吞号 = 该维度永不复评）。
#[tokio::test]
async fn estop_park_dedup_does_not_swallow_cross_kind() {
    let (deps, _ws) = review_deps("estop-cross-kind");
    let parent = issue_in_review(&deps.store, "跨维度停车", "", "交付");
    deps.estop.trigger();

    // 第一检查点：父单也被当普通单评审 → (Issue, id) 入队。
    let reviewed = review_issue(&deps, parent.id, ReviewCtx::first_stage())
        .await
        .unwrap();
    assert!(!reviewed, "estop 冻结中不得评审");

    // 第二检查点：同一单走父单收口 → (Parent, id) 必须独立入队，不得吞。
    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(!reviewed, "estop 冻结中不得做父单收口评审");

    let parked = deps.estop_parked.lock().unwrap().clone();
    assert!(
        parked.contains(&(ParkedKind::Issue, parent.id))
            && parked.contains(&(ParkedKind::Parent, parent.id)),
        "同单跨维度停车必须两维都在队（BUG-6：裸 issue_id 去重会吞第二维）: {parked:?}"
    );
    // 重复触发同一维度不刷队（去重仍生效）。
    let _ = review_parent_issue(&deps, parent.id).await.unwrap();
    let parked = deps.estop_parked.lock().unwrap().clone();
    assert_eq!(
        parked
            .iter()
            .filter(|&&(k, _)| k == ParkedKind::Parent)
            .count(),
        1,
        "同维度重复停车必须去重: {parked:?}"
    );
}

// ----------：review_project_completion 跳过路径（不触 LLM） ----------

#[tokio::test]
async fn f3_config_gate_skips_project_review() {
    let (deps, _ws) = review_deps("f3-gate-off");
    // 无 config.json：auto_review 默认 true，但 review.auto_close_project
    // 默认 false → 双保险第二闸拦住。
    let pid = deps
        .store
        .create_project(
            "默认关项目",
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
    let reviewed = review_project_completion(&deps, pid).await.unwrap();
    assert!(!reviewed, "auto_close_project 默认关不得自动收口");
    // 显式 auto_review=false 同样拦住（即便 auto_close_project=true）。
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_review":false,"review":{"auto_close_project":true}}}"#,
    )
    .unwrap();
    let reviewed = review_project_completion(&deps, pid).await.unwrap();
    assert!(!reviewed, "auto_review 总闸关时不得自动收口");
}

#[tokio::test]
async fn f3_non_done_parent_and_cancelled_child_skip_review() {
    use nemesis_board::{IssueStatus, NewIssue};

    let (deps, _ws) = review_deps("f3-race-guards");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"review":{"auto_close_project":true}}}"#,
    )
    .unwrap();
    // 总监穷尽适配（停车出口接总监批3）：范围缺口/项目收口臂裁决走总监，
    // 判不可达成 → 旧「停车转人工」终局断言语义对齐。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", ""),
        }),
    );
    let creator = nemesis_board::Actor::agent("node-a");
    // ① 存在非 done 顶层父单（竞态防御复核）→ 跳过。
    let pid = deps
        .store
        .create_project(
            "竞态项目",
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
    deps.store
        .create_issue(NewIssue {
            title: "未完成父单".to_string(),
            creator: creator.clone(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    let reviewed = review_project_completion(&deps, pid).await.unwrap();
    assert!(!reviewed, "存在非 done 顶层父单必须跳过");
    assert_eq!(
        deps.store.get_project(pid).unwrap().status,
        "active",
        "跳过路径不得动项目状态"
    );

    // ② cancelled 子单（done 父单之下的隐藏缺口）= 范围缺口 → 升级转人工
    //（BUG 2026-12-01 生产审计：复核口径 settled——cancelled 是终态不再
    // 挡复核，范围缺口臂由纯日志跳过升级为缺陷闸门同款停车面；重放开单
    // 或人工收口由人裁决，项目状态不动）。
    let pid2 = deps
        .store
        .create_project(
            "缺口项目",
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
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "含缺口父单".to_string(),
            creator: creator.clone(),
            project_id: Some(pid2),
            ..Default::default()
        })
        .unwrap();
    let child = deps
        .store
        .create_issue(NewIssue {
            title: "被取消子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            project_id: Some(pid2),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::Done, &creator)
        .unwrap();
    deps.store
        .transition_issue(child.id, IssueStatus::Cancelled, &creator)
        .unwrap();
    let reviewed = review_project_completion(&deps, pid2).await.unwrap();
    assert!(reviewed, "范围缺口升级臂完成裁决闭环（Ok(true)）");
    assert_eq!(deps.store.get_project(pid2).unwrap().status, "active");
    let comments = deps.store.list_comments(parent.id).unwrap();
    let gap = comments
        .iter()
        .find(|c| c.content.contains("[范围缺口]"))
        .expect("父单必须有范围缺口升级评论");
    assert!(
        gap.content.contains(&child.number),
        "评论须含 cancelled 单号 {}: {}",
        child.number,
        gap.content
    );
    let acts = deps.store.list_activity(parent.id).unwrap();
    assert!(
        acts.iter().any(|a| {
            a.action == "auto_decide"
                && a.details
                    .as_deref()
                    .is_some_and(|d| d.contains("project_range_gap"))
        }),
        "范围缺口决策必须入审计账"
    );
}

// ----------：apply_project_review_outcome 三态落盘（不经 LLM） ----------

/// 落盘夹具：项目 + 1 个顶层父单（返回三者）。
fn f3_fixture(deps: &BoardReviewDeps, name: &str) -> (i64, nemesis_board::Issue) {
    use nemesis_board::NewIssue;
    let pid = deps
        .store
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
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: format!("{name}父单"),
            creator: nemesis_board::Actor::agent("admin"),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    (pid, parent)
}

fn f3_output(verdict: nemesis_board::ReviewVerdict, gap: &str) -> nemesis_board::ReviewOutput {
    nemesis_board::ReviewOutput {
        verdict,
        reasons: vec!["测试理由".to_string()],
        gap: gap.to_string(),
        gap_kind: None,
        experience: None,
        need_evidence: None,
        evidence_request: None,
        criteria: Vec::new(),
        unknowns: Vec::new(),
        gap_closure: Vec::new(),
        intent_anchor_coarse: None,
        anchor_question: None,
        split_vote: false,
        scope_expansions: Vec::new(),
    }
}

#[tokio::test]
async fn f3_pass_completes_project() {
    let (deps, _ws) = review_deps("f3-pass");
    let (pid, parent) = f3_fixture(&deps, "收口通过");
    apply_project_review_outcome(
        &deps,
        &deps.store.get_project(pid).unwrap(),
        &[parent],
        &f3_output(nemesis_board::ReviewVerdict::Pass, ""),
    )
    .await
    .unwrap();
    assert_eq!(
        deps.store.get_project(pid).unwrap().status,
        "completed",
        "PASS 必须 completed（auto_close_project 即收口授权）"
    );
}

#[tokio::test]
async fn f3_fail_rolls_back_completed_and_comments_parents() {
    let (deps, _ws) = review_deps("f3-rollback");
    let (pid, parent) = f3_fixture(&deps, "收口回滚");
    // 状态机主链两跳到 completed（active 不可直达 completed）。
    deps.store
        .update_project(
            pid,
            &nemesis_board::ProjectPatch {
                status: Some("in_progress".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    deps.store
        .update_project(
            pid,
            &nemesis_board::ProjectPatch {
                status: Some("completed".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

    apply_project_review_outcome(
        &deps,
        &deps.store.get_project(pid).unwrap(),
        std::slice::from_ref(&parent),
        &f3_output(nemesis_board::ReviewVerdict::Fail, "缺少 B 模块交付"),
    )
    .await
    .unwrap();
    assert_eq!(
        deps.store.get_project(pid).unwrap().status,
        "in_progress",
        "FAIL 必须 completed→in_progress 回滚（F2 状态机合法转移）"
    );
    let comments = deps.store.list_comments(parent.id).unwrap();
    let c = comments
        .iter()
        .find(|c| c.content.contains("收口验收未定案"))
        .expect("缺口评论必须落父单线程");
    assert!(
        c.content.contains("缺少 B 模块交付"),
        "差距必须可见: {}",
        c.content
    );
    assert!(
        c.content.contains("不自动重开父单"),
        "边界声明必须在: {}",
        c.content
    );
    // 父单状态不动（不自动重开）：落盘前后 status 必须一致。
    let before = deps.store.get_issue(parent.id).unwrap().status;
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        before,
        "F3 不得自动重开/改动父单状态"
    );
}

#[tokio::test]
async fn f3_fail_on_active_project_keeps_status_but_comments() {
    let (deps, _ws) = review_deps("f3-active");
    // 项目本就 active/in_progress：FAIL 不需要回滚（只评论）。
    let (pid, parent) = f3_fixture(&deps, "活跃项目");
    assert_eq!(deps.store.get_project(pid).unwrap().status, "active");
    apply_project_review_outcome(
        &deps,
        &deps.store.get_project(pid).unwrap(),
        std::slice::from_ref(&parent),
        &f3_output(nemesis_board::ReviewVerdict::Unsure, ""),
    )
    .await
    .unwrap();
    assert_eq!(
        deps.store.get_project(pid).unwrap().status,
        "active",
        "非 completed 项目无状态可回滚，必须原样保留"
    );
    assert!(
        deps.store
            .list_comments(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("收口验收未定案")),
        "UNSURE 也要落转人工评论"
    );
}

#[tokio::test]
async fn f3_archived_project_never_rolled_back() {
    let (deps, _ws) = review_deps("f3-archived");
    let (pid, parent) = f3_fixture(&deps, "归档项目");
    deps.store
        .update_project(
            pid,
            &nemesis_board::ProjectPatch {
                status: Some("archived".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    apply_project_review_outcome(
        &deps,
        &deps.store.get_project(pid).unwrap(),
        std::slice::from_ref(&parent),
        &f3_output(nemesis_board::ReviewVerdict::Fail, "迟到的差评"),
    )
    .await
    .unwrap();
    assert_eq!(
        deps.store.get_project(pid).unwrap().status,
        "archived",
        "archived 完全不动（只 warn + 评论）"
    );
    assert!(
        deps.store
            .list_comments(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("迟到的差评")),
        "评论照常留痕（人工可读）"
    );
}

#[tokio::test]
async fn f3_pass_auto_completes_umbrella_issue() {
    // 修复2（四场景真机发现#5）：PASS 收口时 backlog 伞单自动置 done
    // + 容器单语义评论 + 系统审计评论；实单与项目状态不受影响。
    let (deps, _ws) = review_deps("f3-umbrella");
    let pid = deps
        .store
        .create_project(
            "伞单收口",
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
    let creator = nemesis_board::Actor::agent("admin");
    let umbrella = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "伞单收口".to_string(),
            creator: creator.clone(),
            project_id: Some(pid),
            origin: Some(nemesis_board::models::TaskOrigin {
                origin_type: "project".to_string(),
                origin_id: pid.to_string(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    let real = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "伞单收口父单".to_string(),
            creator: creator.clone(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(real.id, nemesis_board::IssueStatus::Done, &creator)
        .unwrap();
    assert_ne!(
        deps.store.get_issue(umbrella.id).unwrap().status,
        nemesis_board::IssueStatus::Done,
        "前置：伞单未完成（人工不收容器单）"
    );

    apply_project_review_outcome(
        &deps,
        &deps.store.get_project(pid).unwrap(),
        &[umbrella.clone(), real.clone()],
        &f3_output(nemesis_board::ReviewVerdict::Pass, ""),
    )
    .await
    .unwrap();

    assert_eq!(
        deps.store.get_project(pid).unwrap().status,
        "completed",
        "PASS 照常 completed"
    );
    assert_eq!(
        deps.store.get_issue(umbrella.id).unwrap().status,
        nemesis_board::IssueStatus::Done,
        "伞单必须自动完成"
    );
    let comments = deps.store.list_comments(umbrella.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("伞单自动完成")),
        "容器单语义评论必须落伞单: {comments:?}"
    );
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("跳过评审直达完成")),
        "system actor 审计评论必须在: {comments:?}"
    );
    assert_eq!(
        deps.store.get_issue(real.id).unwrap().status,
        nemesis_board::IssueStatus::Done,
        "实单状态不动"
    );
}

/// BUG-20261225-022 回归锁：项目收口未定案停车臂（Parked），批 3 事实评论
/// 已前置落**全部**父单——镜像父单的停车评论只补档案指针，不得把整段
/// 差距/未定案正文再落一遍（同 range_gap / defect_gate 两姊妹臂「不重复
/// 正文」契约）。变异方向：镜像评论重新拼回 {context} → 未定案计数 2 红。
#[tokio::test]
async fn f3_fail_parked_mirror_context_posted_once() {
    let (deps, _ws) = review_deps("f3-parked-mirror");
    let pid = deps
        .store
        .create_project(
            "镜像停车",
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
    let creator = nemesis_board::Actor::agent("admin");
    let carrier = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "镜像停车载体父单".to_string(),
            creator: creator.clone(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    let mirror = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "镜像停车镜像父单".to_string(),
            creator: creator.clone(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    // 总监「判不可达成」→ 载体单 terminal_close → AdjudicatedExit::Parked，
    // 镜像父单走镜像评论臂。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "镜像父单重复差距"),
        }),
    );

    apply_project_review_outcome(
        &deps,
        &deps.store.get_project(pid).unwrap(),
        &[carrier.clone(), mirror.clone()],
        &f3_output(nemesis_board::ReviewVerdict::Fail, "镜像父单重复差距"),
    )
    .await
    .unwrap();

    let mirror_comments = deps.store.list_comments(mirror.id).unwrap();
    let unresolved_count = mirror_comments
        .iter()
        .filter(|c| c.content.contains("收口验收未定案"))
        .count();
    assert_eq!(
        unresolved_count, 1,
        "镜像父单的未定案事实评论必须恰好一条（批 3 前置落库），停车臂不得重复正文: {mirror_comments:?}"
    );
    let pointer = mirror_comments
        .iter()
        .find(|c| c.content.contains("停车现场已存档"))
        .expect("镜像父单必须有停车档案指针评论（U-A resume 载体）");
    assert!(
        !pointer.content.contains("差距："),
        "停车指针评论不得携带差距正文（重复落库即本 BUG 回归）: {}",
        pointer.content
    );
    // 载体单：事实底座在场即可（🎩 终局评论内嵌 trigger 引文，不做精确计数）。
    assert!(
        deps.store
            .list_comments(carrier.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("收口验收未定案")),
        "载体单事实评论必须在前置循环落库"
    );
}

// ===== / 多检查员聚合（aggregate_verdicts 纯函数穷举）=====

fn pv(verdict: ReviewVerdict) -> nemesis_board::ReviewOutput {
    nemesis_board::ReviewOutput {
        verdict,
        reasons: Vec::new(),
        gap: String::new(),
        gap_kind: None,
        experience: None,
        need_evidence: None,
        evidence_request: None,
        criteria: Vec::new(),
        unknowns: Vec::new(),
        gap_closure: Vec::new(),
        intent_anchor_coarse: None,
        anchor_question: None,
        split_vote: false,
        scope_expansions: Vec::new(),
    }
}

#[test]
fn aggregate_all_pass() {
    let out = aggregate_verdicts(
        3,
        vec![
            pv(ReviewVerdict::Pass),
            pv(ReviewVerdict::Pass),
            pv(ReviewVerdict::Pass),
        ],
    );
    assert_eq!(out.verdict, ReviewVerdict::Pass);
    assert!(
        out.reasons[0].contains("3 位检查员投票：PASS×3 FAIL×0 UNSURE×0"),
        "投票注记首条：{:?}",
        out.reasons[0]
    );
}

#[test]
fn aggregate_all_fail() {
    let mut o = pv(ReviewVerdict::Fail);
    o.gap = "差距 A".into();
    let out = aggregate_verdicts(2, vec![o, pv(ReviewVerdict::Fail)]);
    assert_eq!(out.verdict, ReviewVerdict::Fail);
    assert_eq!(out.gap, "差距 A", "首个非空 gap 胜出");
}

#[test]
fn aggregate_split_2pass_1fail_is_split_vote_not_pass() {
    // 2 PASS + 1 FAIL(need_evidence)：全票通过制（2026-12-05）——一票
    // 否决，分裂结论不得 PASS；落 Unsure + split_vote（检查员分歧 →
    // 判据不可判定走修订阶梯）；证据请求随 Unsure 结论保留。
    let mut o = pv(ReviewVerdict::Fail);
    o.need_evidence = Some(true);
    o.evidence_request = Some("取证".into());
    let out = aggregate_verdicts(3, vec![pv(ReviewVerdict::Pass), o, pv(ReviewVerdict::Pass)]);
    assert_eq!(out.verdict, ReviewVerdict::Unsure);
    assert!(out.split_vote, "PASS/FAIL 两派在场 = 分歧标记");
    assert_eq!(out.need_evidence, Some(true), "Unsure 结论保留证据请求");
    assert_eq!(out.evidence_request.as_deref(), Some("取证"));
}

#[test]
fn aggregate_2pass_1unsure_not_unanimous_is_evidence_gap() {
    // 2 PASS + 1 UNSURE：无人反对但非全票 → 不通过（全票通过制）；
    // 无 FAIL 在场 = 证据缺口形态（split_vote=false → 取证/二段评审）。
    let out = aggregate_verdicts(
        3,
        vec![
            pv(ReviewVerdict::Pass),
            pv(ReviewVerdict::Pass),
            pv(ReviewVerdict::Unsure),
        ],
    );
    assert_eq!(out.verdict, ReviewVerdict::Unsure);
    assert!(!out.split_vote, "非竞争分裂是证据缺口不是分歧");
}

#[test]
fn aggregate_majority_fail_2_1() {
    // 2 FAIL + 1 PASS：否决过半即返工（保守方向过半即可——PASS 一票
    // 不阻塞否决；错收危险，返工安全）。
    let out = aggregate_verdicts(
        3,
        vec![
            pv(ReviewVerdict::Fail),
            pv(ReviewVerdict::Pass),
            pv(ReviewVerdict::Fail),
        ],
    );
    assert_eq!(out.verdict, ReviewVerdict::Fail);
    assert!(!out.split_vote, "定案结论（含否决）不挂分歧标记");
}

#[test]
fn aggregate_tie_goes_unsure_and_keeps_evidence() {
    // 1 PASS + 1 FAIL（2 人分裂）：Unsure + split_vote（判据不可判定
    // 走修订阶梯，不转人工——决议二）；任一路 need_evidence 保留。
    let mut o = pv(ReviewVerdict::Fail);
    o.need_evidence = Some(true);
    o.evidence_request = Some("回报关键输出原文".into());
    let out = aggregate_verdicts(2, vec![pv(ReviewVerdict::Pass), o]);
    assert_eq!(out.verdict, ReviewVerdict::Unsure);
    assert!(out.split_vote);
    assert_eq!(out.need_evidence, Some(true));
    assert_eq!(out.evidence_request.as_deref(), Some("回报关键输出原文"));
}

#[test]
fn aggregate_all_unsure_unsure() {
    let mut o = pv(ReviewVerdict::Unsure);
    o.need_evidence = Some(true);
    let out = aggregate_verdicts(2, vec![o, pv(ReviewVerdict::Unsure)]);
    assert_eq!(out.verdict, ReviewVerdict::Unsure);
    assert_eq!(out.need_evidence, Some(true));
}

#[test]
fn aggregate_reasons_merge_dedup_and_invalid_note() {
    // requested=3 但只有 2 路有效：无效注记 + 各路理由去重合并保序。
    let mut a = pv(ReviewVerdict::Pass);
    a.reasons = vec!["共享理由".into(), "A 独有".into()];
    let mut b = pv(ReviewVerdict::Pass);
    b.reasons = vec!["共享理由".into(), " B 独有 ".into()];
    let out = aggregate_verdicts(3, vec![a, b]);
    assert!(
        out.reasons
            .iter()
            .any(|r| r.contains("另有 1 位检查员输出无效未计票")),
        "无效路注记：{:?}",
        out.reasons
    );
    let shared = out
        .reasons
        .iter()
        .filter(|r| r.trim() == "共享理由")
        .count();
    assert_eq!(shared, 1, "跨路重复理由去重");
    assert!(out.reasons.iter().any(|r| r == "A 独有"));
    assert!(
        out.reasons.iter().any(|r| r == "B 独有"),
        "理由 trim 后入列"
    );
    // 投票注记恒为首条。
    assert!(out.reasons[0].starts_with("3 位检查员投票："));
}

#[test]
fn aggregate_single_checker_passthrough() {
    // checkers=1 回归：单路聚合 = 原输出语义（verdict/gap/experience 原样）。
    let mut o = pv(ReviewVerdict::Pass);
    o.reasons = vec!["唯一理由".into()];
    o.gap = String::new();
    let out = aggregate_verdicts(1, vec![o]);
    assert_eq!(out.verdict, ReviewVerdict::Pass);
    assert_eq!(
        out.reasons[0],
        "1 位检查员投票：PASS×1 FAIL×0 UNSURE×0（全票通过制）"
    );
    assert_eq!(out.reasons[1], "唯一理由");
    assert_eq!(out.gap, "");
}

// ===== c §③：聚合逐条三态（criteria 取首个非空 / unknowns 合并）=====

fn pvc(
    verdict: ReviewVerdict,
    criteria: Vec<nemesis_board::CriterionVerdict>,
) -> nemesis_board::ReviewOutput {
    let mut o = pv(verdict);
    o.criteria = criteria;
    o
}

fn crit(
    criterion: &str,
    verdict: ReviewVerdict,
    evidence: &str,
) -> nemesis_board::CriterionVerdict {
    nemesis_board::CriterionVerdict {
        criterion: criterion.into(),
        verdict,
        evidence: evidence.into(),
    }
}

#[test]
fn aggregate_criteria_takes_first_non_empty() {
    // 条目文本难逐字对齐 → 不做按条多数决，取首个非空的一份（最完整
    // 的检查员视图）；此前检查员条目为空不阻塞。
    let a = pvc(
        ReviewVerdict::Fail,
        vec![crit("条目 A1", ReviewVerdict::Fail, "证据 A1")],
    );
    let b = pvc(
        ReviewVerdict::Fail,
        vec![crit("条目 B1", ReviewVerdict::Fail, "证据 B1")],
    );
    let out = aggregate_verdicts(3, vec![pv(ReviewVerdict::Fail), a, b]);
    assert_eq!(out.criteria.len(), 1, "取首个非空，不合并两份");
    assert_eq!(out.criteria[0].criterion, "条目 A1");
    assert_eq!(out.criteria[0].evidence, "证据 A1");
    // 全部为空条目 → 聚合为空（旧格式降级语义）。
    let out2 = aggregate_verdicts(2, vec![pv(ReviewVerdict::Fail), pv(ReviewVerdict::Fail)]);
    assert!(out2.criteria.is_empty());
}

#[test]
fn aggregate_unknowns_merge_dedup_preserve_order() {
    // unknowns 保守合并全部检查员的盲区：按序去重 + trim + 跳过空白项。
    let mut a = pv(ReviewVerdict::Unsure);
    a.unknowns = vec!["性能口径未写明".into(), "  ".into()];
    let mut b = pv(ReviewVerdict::Unsure);
    b.unknowns = vec!["性能口径未写明 ".into(), "环境依赖是否计入".into()];
    let mut c = pv(ReviewVerdict::Unsure);
    c.unknowns = vec!["环境依赖是否计入".into(), "超时策略归属".into()];
    let out = aggregate_verdicts(3, vec![a, b, c]);
    assert_eq!(
        out.unknowns,
        vec![
            "性能口径未写明".to_string(),
            "环境依赖是否计入".to_string(),
            "超时策略归属".to_string(),
        ],
        "按序去重合并，trim 后比对"
    );
}

#[test]
fn aggregate_split_criteria_passthrough() {
    // 少数意见透传：2 PASS + 1 FAIL(带 FAIL 条) → 全票通过制下分裂不定案
    // （Unsure+split_vote），FAIL 路的条目照实进聚合（渲染层照列少数意），
    // 不在聚合层改判条目（parse_review 的互斥校验只管单路 LLM 输出，
    // 聚合是系统合成）。
    let fail_route = pvc(
        ReviewVerdict::Fail,
        vec![crit("branch 名", ReviewVerdict::Fail, "清单无 branch")],
    );
    let out = aggregate_verdicts(
        3,
        vec![pv(ReviewVerdict::Pass), fail_route, pv(ReviewVerdict::Pass)],
    );
    assert_eq!(
        out.verdict,
        ReviewVerdict::Unsure,
        "分裂票不通过（一票否决）"
    );
    assert!(out.split_vote);
    assert_eq!(out.criteria.len(), 1);
    assert_eq!(out.criteria[0].verdict, ReviewVerdict::Fail);
    // 渲染层照实列出该条（含 [anchor] 等前缀原样保留）。
    let rendered = nemesis_board::render_gap_with_criteria(&out);
    assert!(rendered.contains("[FAIL] branch 名"), "{rendered}");
}

// ===== c §③：unknowns 落盘（persist_unknowns 直测 store 流）=====

#[test]
fn persist_unknowns_writes_system_comment_with_markers() {
    let (deps, _ws) = review_deps("persist-unknowns");
    let (_pid, parent) = f3_fixture(&deps, "存疑落盘");
    persist_unknowns(
        &deps.store,
        parent.id,
        &[
            "超时重试口径未写明".to_string(),
            "  ".to_string(), // 空白项跳过（防御：聚合层已滤，这里兜底）
        ],
    );
    let comments = deps.store.list_comments(parent.id).unwrap();
    let c = comments
        .iter()
        .find(|c| c.content.contains("评审存疑事项"))
        .expect("unknown 清单必须落系统评论");
    assert_eq!(c.ctype, nemesis_board::CommentType::System);
    assert_eq!(c.author.kind, "system");
    assert_eq!(c.author.id, "board-review");
    assert!(
        c.content.contains("\nunknown: 超时重试口径未写明"),
        "{}",
        c.content
    );
    assert!(
        !c.content.contains("unknown:  \n") && !c.content.ends_with("unknown: "),
        "空白项不得落标记行: {:?}",
        c.content
    );
}

#[test]
fn persist_unknowns_dedup_against_existing_marks() {
    let (deps, _ws) = review_deps("persist-unknowns-dedup");
    let (_pid, parent) = f3_fixture(&deps, "存疑去重");
    let unknowns = vec!["性能口径未写明".to_string()];
    persist_unknowns(&deps.store, parent.id, &unknowns);
    // 同一轮重放（复评幂等）：全部已落 → 不再出新评论。
    persist_unknowns(&deps.store, parent.id, &unknowns);
    let marked = deps
        .store
        .list_comments(parent.id)
        .unwrap()
        .into_iter()
        .filter(|c| c.content.contains("unknown: 性能口径未写明"))
        .count();
    assert_eq!(marked, 1, "重复 unknown 不重复落");
    // 增量盲区：旧项已落 + 新项未落 → 只落新项。
    persist_unknowns(
        &deps.store,
        parent.id,
        &[
            "性能口径未写明".to_string(),
            "环境依赖是否计入验收".to_string(),
        ],
    );
    let incremental = deps
        .store
        .list_comments(parent.id)
        .unwrap()
        .into_iter()
        .filter(|c| c.content.contains("评审存疑事项"))
        .count();
    assert_eq!(incremental, 2, "增量轮落一条只含新项的聚合评论");
    let second = deps
        .store
        .list_comments(parent.id)
        .unwrap()
        .into_iter()
        .find(|c| c.content.contains("环境依赖是否计入验收"))
        .expect("增量评论在场");
    assert!(
        !second.content.contains("性能口径未写明"),
        "增量评论只含新项: {:?}",
        second.content
    );
}

// BUG-20261207-005 回归锁:去重必须逐行精确匹配(消费侧 finish.rs 同款),
// substring contains 的两条假阴路径——前缀碰撞 / 人工引用标记原文——都
// 会让新 unknown 批次漏落,FINISH 谓词 ④ 漏看未裁决批次提前收口。
fn system_comment_has_unknown_line(
    store: &nemesis_board::BoardStore,
    issue_id: i64,
    text: &str,
) -> bool {
    let marker = format!("unknown: {text}");
    store
        .list_comments(issue_id)
        .unwrap()
        .iter()
        .filter(|c| c.author.kind == "system")
        .any(|c| c.content.lines().any(|l| l.trim() == marker))
}

#[test]
fn persist_unknowns_prefix_collision_logs_new_batch() {
    let (deps, _ws) = review_deps("persist-unknowns-prefix");
    let (_pid, parent) = f3_fixture(&deps, "存疑前缀碰撞");
    // 历史批次:长 unknown 落盘 + admin 回复裁决。
    persist_unknowns(&deps.store, parent.id, &["内存泄漏在池X".to_string()]);
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: parent.id,
            author: nemesis_board::Actor::admin("human"),
            content: "内存泄漏在池X 已修复。".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    // 新轮短前缀 unknown:substring 时代被历史行误吞,逐行匹配必须落盘。
    persist_unknowns(&deps.store, parent.id, &["内存泄漏".to_string()]);
    assert!(
        system_comment_has_unknown_line(&deps.store, parent.id, "内存泄漏"),
        "短前缀 unknown 必须落新批次"
    );
    // 历史长项同文重放仍幂等(逐行匹配不影响同文去重)。
    persist_unknowns(&deps.store, parent.id, &["内存泄漏在池X".to_string()]);
    let long_marks = deps
        .store
        .list_comments(parent.id)
        .unwrap()
        .into_iter()
        .filter(|c| {
            c.author.kind == "system"
                && c.content
                    .lines()
                    .any(|l| l.trim() == "unknown: 内存泄漏在池X")
        })
        .count();
    assert_eq!(long_marks, 1, "同文重放不重复落");
}

#[test]
fn persist_unknowns_human_quote_does_not_suppress_new_batch() {
    let (deps, _ws) = review_deps("persist-unknowns-human-quote");
    let (_pid, parent) = f3_fixture(&deps, "存疑人工引用");
    // 人工回复引用了某 unknown 原文(该文本从未由评审落过系统批次)。
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: parent.id,
            author: nemesis_board::Actor::admin("human"),
            content: "关于 unknown: 环境依赖是否计入验收,请补充说明。".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    // 评审轮标记同一 unknown:substring 时代被人工回复误吞,必须落新批次
    // (批次裁决语义:admin 引用≠裁决,未落批次=FINISH ④ 永远看不到)。
    persist_unknowns(
        &deps.store,
        parent.id,
        &["环境依赖是否计入验收".to_string()],
    );
    assert!(
        system_comment_has_unknown_line(&deps.store, parent.id, "环境依赖是否计入验收"),
        "人工回复引用不得压制评审新批次落盘"
    );
}

#[test]
fn persist_unknowns_noop_when_empty_or_all_deduped() {
    let (deps, _ws) = review_deps("persist-unknowns-noop");
    let (_pid, parent) = f3_fixture(&deps, "存疑空转");
    let before = deps.store.list_comments(parent.id).unwrap().len();
    persist_unknowns(&deps.store, parent.id, &[]);
    persist_unknowns(&deps.store, parent.id, &["   ".to_string()]);
    assert_eq!(
        deps.store.list_comments(parent.id).unwrap().len(),
        before,
        "空/全空白 unknowns 不落评论"
    );
}

/// 并行面板保序（goal 测试项）：Semaphore 限并发 + join_all 汇集后，
/// 各检查员产出经聚合仍按输入序参与裁决（首个非空 gap/experience 取
/// 输入序首位）。用面板同构的并发形态验证组合语义。
#[tokio::test]
async fn panel_pipeline_preserves_checker_order() {
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(PANEL_CONCURRENCY));
    let mut futs = Vec::new();
    for i in 0..5usize {
        let sem = std::sync::Arc::clone(&sem);
        futs.push(async move {
            let _permit = sem.acquire_owned().await;
            let mut o = pv(ReviewVerdict::Unsure);
            o.gap = format!("gap-from-checker-{i}");
            o
        });
    }
    let results: Vec<nemesis_board::ReviewOutput> = futures::future::join_all(futs).await;
    let out = aggregate_verdicts(5, results);
    assert_eq!(
        out.gap, "gap-from-checker-0",
        "join_all 保序 → 首个非空 gap 属 0 号检查员"
    );
}

// ===== / 回归：项目级验收标准聚合（join_project_review_ac 纯函数）=====

fn parent_with_ac(number: &str, ac: Option<&str>) -> nemesis_board::Issue {
    use nemesis_board::NewIssue;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let store = nemesis_board::BoardStore::open(
        &std::env::temp_dir().join(format!("nb-review-joinac-{}-{n}", std::process::id())),
        "NB",
    )
    .unwrap();
    let mut issue = store
        .create_issue(NewIssue {
            title: format!("父单 {number}"),
            acceptance_criteria: ac.map(String::from),
            ..Default::default()
        })
        .unwrap();
    // 聚合函数只读 number/acceptance_criteria 两个字段；number 直接改内存
    // 副本为测试标注值（建单分配的自增号对断言无意义）。
    issue.number = number.to_string();
    issue
}

#[test]
fn join_project_ac_project_first_then_parents() {
    // 契约更新：store 建单自动生成 AC——要测聚合函数的 None 臂
    // （空 AC 父单不产生空段）必须显式抹掉生成值，模拟存量缺 AC 单。
    let mut nb2 = parent_with_ac("NB-2", None);
    nb2.acceptance_criteria = None;
    let parents = vec![
        parent_with_ac("NB-1", Some("标准一")),
        nb2,
        parent_with_ac("NB-3", Some("  标准三  ")),
    ];
    let joined = join_project_review_ac(Some("项目级标准"), &parents);
    // 【label】独立成行（根修）：拼进 AC 首行会把每段第一条
    // [CHECK] 锚点挤离行首，被 parse_anchors 静默吞掉——label 必须自成
    // 一行，AC 原样顶格。
    assert!(
        joined.starts_with("【项目级】\n项目级标准\n"),
        "项目级 AC 排首段（label 独立成行）：{joined}"
    );
    assert!(joined.contains("【NB-1】\n标准一\n"));
    assert!(!joined.contains("NB-2"), "空 AC 父单不产生空段");
    assert!(joined.contains("【NB-3】\n标准三\n"), "父单 AC trim 后入段");
    assert!(joined.contains("---"), "段间分隔符");
}

/// 锚点行顶格保全：AC 内的 [CHECK] 行经聚合后必须仍在行首（否则锚点
/// 被吞、客观核验静默失效—— 真机实证过 re:index.html 蒸发）。
#[test]
fn join_project_ac_preserves_anchor_line_positions() {
    let parents = vec![parent_with_ac(
        "NB-1",
        Some("[CHECK] re:子单交付词\n[CHECK] file:out/x.md exists"),
    )];
    let joined = join_project_review_ac(Some("[CHECK] re:项目级词"), &parents);
    for line in joined.lines() {
        if line.contains("[CHECK]") {
            assert!(
                line.trim_start().starts_with("[CHECK]"),
                "[CHECK] 行必须顶格（label 不得拼进锚点行）: {line}"
            );
        }
    }
    assert!(joined.contains("\n[CHECK] re:项目级词"));
}

#[test]
fn join_project_ac_empty_project_ac_skipped() {
    let parents = vec![parent_with_ac("NB-1", Some("标准一"))];
    let joined = join_project_review_ac(Some("  "), &parents);
    assert!(
        joined.starts_with("【NB-1】"),
        "空白项目级 AC 跳过：{joined}"
    );
    // 全空 → 空串（评审 prompt 拿 None 语义由调用方处理）。
    let none = join_project_review_ac(None, &[]);
    assert_eq!(none, "");
}

// ---------- 决策审计词表（全自动流转）----------

/// 单一写入点词表断言：全部 8 个处置臂（auto_accept/suggest_manual/
/// redispatch/escalate_human/parent_auto_close/parent_escalate_human/
/// project_complete/project_escalate_human）都经 `record_auto_decide`
/// 落 `auto_decide` 活动，details = `{decision, verdict,..extra}` 合并，
/// actor = agent(node_id)。本测试钉死写入点的 action 词、details 形状
/// 与 extra 键合并语义（审计流 board.audit.list / rollback 依赖它）。
#[test]
fn record_auto_decide_writes_action_word_and_details_shape() {
    use nemesis_board::NewIssue;
    let (deps, _ws) = review_deps("audit-word");
    let issue = deps
        .store
        .create_issue(NewIssue {
            title: "词表断言".into(),
            ..Default::default()
        })
        .unwrap();

    record_auto_decide(
        &deps,
        issue.id,
        "auto_accept",
        "PASS",
        serde_json::json!({ "gap": "", "note": "锚点全过" }),
    );
    // 失败静默（warn）不炸验收：不存在的 issue_id 不 panic。
    record_auto_decide(&deps, 999_999, "redispatch", "FAIL", serde_json::json!({}));

    let rows = deps
        .store
        .list_recent_activity(500, Some("auto_decide"))
        .unwrap();
    assert_eq!(rows.len(), 1, "失败调用不落行");
    let row = &rows[0];
    assert_eq!(row.activity.action, "auto_decide");
    assert_eq!(row.activity.actor.kind, "agent");
    assert_eq!(row.activity.actor.id, "node-a");
    let details: serde_json::Value =
        serde_json::from_str(row.activity.details.as_deref().unwrap()).unwrap();
    assert_eq!(details["decision"], "auto_accept");
    assert_eq!(details["verdict"], "PASS");
    assert_eq!(details["note"], "锚点全过");
    assert!(details.get("gap").is_some(), "extra 键合并进 details");
}

/// 授权血统：`record_auto_decide` 从单子 origin 读血统——
/// autopilot 单 details 带 `rule`（建单时烧入 origin_meta 的
/// `rule_version={id}@{updated_at}`，取自单子行不可变，不随规则现状态
/// 漂移——重派沿用旧授权延续语义）+ `origin_type`/`origin_id`；
/// 无 origin 的手工单不写字段（诚实缺席，不伪造）。
#[test]
fn record_auto_decide_carries_issue_origin_lineage() {
    use nemesis_board::{NewIssue, models::TaskOrigin};
    let (deps, _ws) = review_deps("audit-lineage");
    let mut ap_ni = NewIssue {
        title: "autopilot 单".into(),
        ..Default::default()
    };
    ap_ni.origin = Some(TaskOrigin {
        origin_type: "autopilot".into(),
        origin_id: "7".into(),
        origin_meta: [
            ("rule_version".to_string(), "7@1731000000".to_string()),
            ("mode".to_string(), "live".to_string()),
        ]
        .into_iter()
        .collect(),
    });
    let ap_issue = deps.store.create_issue(ap_ni).unwrap();
    let hand_issue = deps
        .store
        .create_issue(NewIssue {
            title: "手工单".into(),
            ..Default::default()
        })
        .unwrap();

    record_auto_decide(
        &deps,
        ap_issue.id,
        "redispatch",
        "FAIL",
        serde_json::json!({}),
    );
    record_auto_decide(
        &deps,
        hand_issue.id,
        "auto_accept",
        "PASS",
        serde_json::json!({}),
    );

    let rows = deps
        .store
        .list_recent_activity(500, Some("auto_decide"))
        .unwrap();
    assert_eq!(rows.len(), 2);
    let by_issue = |id: i64| {
        rows.iter()
            .find(|r| r.activity.issue_id == id)
            .expect("issue 对应审计行在场")
    };
    let ap_details: serde_json::Value =
        serde_json::from_str(by_issue(ap_issue.id).activity.details.as_deref().unwrap()).unwrap();
    assert_eq!(ap_details["origin_type"], "autopilot");
    assert_eq!(ap_details["origin_id"], "7");
    assert_eq!(ap_details["rule"], "7@1731000000", "血统戳 = 建单时版本");
    let hand_details: serde_json::Value =
        serde_json::from_str(by_issue(hand_issue.id).activity.details.as_deref().unwrap()).unwrap();
    assert!(
        hand_details.get("rule").is_none(),
        "无 origin 手工单不带血统字段（诚实缺席）：{hand_details}"
    );
    assert!(
        hand_details.get("origin_type").is_none(),
        "无 origin 手工单不带 origin 字段：{hand_details}"
    );
}

// ---------- 二期：token 预算维度（board.budget.max_tokens_per_parent）----------

/// 纯聚合：父链全部派发行的 worker 回传用量求和。回归锚（run 4 真机
/// bug）：派发行 worker_id = 派发时 peer 名（`node-b`），账本键 worker 段 =
/// 传输层运行时节点 id（`node-laptop-runtime-b`）——两者不同源，按
/// `/{task_id}` 后缀聚合才能对上；无 usage 行的派发计 0；陌生键的行不计入。
#[test]
fn e1_token_dimension_aggregates_worker_usage() {
    let dir = std::env::temp_dir().join(format!("nb-review-token-ds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ds = nemesis_data::DataStore::open(&dir.join("data.db")).unwrap();
    let (deps, _ws) = review_deps("e1-tokens");
    let creator = nemesis_board::Actor::agent("node-a");
    let parent = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "token 预算父单".to_string(),
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let child = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "token 预算子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    // 派发行 worker_id 记 peer 名（与 dispatch_issue_core 落库同形态）。
    seed_dispatch(&deps.store, "tok-1", parent.id, "node-b");
    seed_dispatch(&deps.store, "tok-2", child.id, "node-c");
    seed_dispatch(&deps.store, "tok-3", parent.id, "node-d"); // 无 usage 行

    let log = |key: &str, input: i64, output: i64| nemesis_data::RequestLog {
        id: 0,
        trace_id: String::new(),
        model: "m".into(),
        provider_type: String::new(),
        input_tokens: input,
        output_tokens: output,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        total_cost_usd: 0.0,
        latency_ms: 0,
        status_code: 200,
        error_message: None,
        is_streaming: false,
        created_at: 0,
        pricing_model: String::new(),
        input_cost_usd: 0.0,
        output_cost_usd: 0.0,
        cache_creation_cost_usd: 0.0,
        cache_read_cost_usd: 0.0,
        first_token_ms: None,
        session_key: key.to_string(),
        reasoning_tokens: None,
    };
    // 账本键 worker 段 = 运行时节点 id（与回调 _rpc.from 同形态），
    // 刻意 ≠ 派发行的 peer 名——精确键在此 fixture 下必须失配。
    ds.insert_request_log(&log("cluster_rpc:node-laptop-runtime-b/tok-1", 100, 20))
        .unwrap();
    ds.insert_request_log(&log("cluster_rpc:node-laptop-runtime-c/tok-2", 50, 30))
        .unwrap();
    // 陌生键（其他任务/会话）不得串账。
    ds.insert_request_log(&log("cluster_rpc:node-z/other", 999, 999))
        .unwrap();

    let total = chain_token_usage_ds(&ds, &deps.store, parent.id);
    assert_eq!(total, 100 + 20 + 50 + 30, "父 + 子派发用量求和 = 200");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 评审 loop 未装配（OnceLock 空）→ 维度 4 诚实放行（预算是保险丝不是
/// 安全闸；budget_breach 不得因缺账本而炸）。
#[tokio::test]
async fn e1_token_dimension_without_datastore_is_honest_pass() {
    let (deps, _ws) = review_deps("e1-token-nods");
    let issue = issue_in_review(&deps.store, "无账本", "", "交付");
    let mut cfg = nemesis_config::BoardFlagConfig::default();
    cfg.budget.max_tokens_per_parent = 1;
    assert!(
        budget_breach(&deps, &issue, &cfg).is_none(),
        "无 DataStore 时 token 维放行"
    );
}

/// 闸 × 阈值矩阵（走 budget_breach 全链 = moderator_loop.data_store 装配
/// 路径）：用量 200 > 阈值 199 → 报超支（文案带维度名与数值）；阈值 200
/// 恰好相等 → 放行（保险丝只在突破时熔断）。
#[tokio::test]
async fn e1_token_breach_gate_matrix_through_moderator_loop() {
    use nemesis_agent::r#loop::{AgentLoop, LlmMessage, LlmProvider, LlmResponse};
    use nemesis_agent::types::AgentConfig;

    struct NullProvider;
    #[async_trait::async_trait]
    impl LlmProvider for NullProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<nemesis_agent::types::ChatOptions>,
            _tools: Vec<nemesis_agent::types::ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "null".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }

    let dir = std::env::temp_dir().join(format!("nb-review-token-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ds = Arc::new(nemesis_data::DataStore::open(&dir.join("data.db")).unwrap());
    ds.insert_request_log(&nemesis_data::RequestLog {
        id: 0,
        trace_id: String::new(),
        model: "m".into(),
        provider_type: String::new(),
        input_tokens: 150,
        output_tokens: 50,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        total_cost_usd: 0.0,
        latency_ms: 0,
        status_code: 200,
        error_message: None,
        is_streaming: false,
        created_at: 0,
        pricing_model: String::new(),
        input_cost_usd: 0.0,
        output_cost_usd: 0.0,
        cache_creation_cost_usd: 0.0,
        cache_read_cost_usd: 0.0,
        first_token_ms: None,
        session_key: "cluster_rpc:node-b/tok-gate-1".to_string(),
        reasoning_tokens: None,
    })
    .unwrap();

    let (mut deps, _ws) = review_deps("e1-token-gate");
    let mut agent_loop = AgentLoop::new(Box::new(NullProvider), AgentConfig::default());
    agent_loop.set_data_store(ds);
    deps.moderator_loop = Arc::new(parking_lot::RwLock::new(None));
    *deps.moderator_loop.write() = Some(Arc::new(agent_loop));

    let issue = issue_in_review(&deps.store, "token 闸矩阵", "", "交付");
    seed_dispatch(&deps.store, "tok-gate-1", issue.id, "node-b");

    let mut cfg = nemesis_config::BoardFlagConfig::default();
    cfg.budget.max_tokens_per_parent = 199;
    let breach = budget_breach(&deps, &issue, &cfg).expect("200 > 199 必须报超支");
    assert!(
        breach.contains("max_tokens_per_parent") && breach.contains("200"),
        "文案必须带维度名与数值: {breach}"
    );
    cfg.budget.max_tokens_per_parent = 200;
    assert!(
        budget_breach(&deps, &issue, &cfg).is_none(),
        "200 <= 200 放行（保险丝只在突破时熔断）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
// ------------------------------------------------------------------
// estop × 集群回归（集群完备性加固）：
// park_sweep_gate（estop 短路 + 节流，gateway sweep 回调的触发闸）
// + spawn_estop_resume_watcher（release → 队列 drain → 按维路由复评）。
// ------------------------------------------------------------------

#[test]
fn sweep_gate_estop_short_circuits_without_consuming_throttle() {
    let base = std::time::Instant::now();
    let mut last: Option<std::time::Instant> = None;

    // 急停挂起：首信号也拒。
    assert!(!super::park_sweep_gate(
        true,
        &mut last,
        base,
        std::time::Duration::from_secs(10)
    ));
    // 关键语义：拒绝**不消耗节流窗口**（last 仍为 None）——急停期间的
    // announce 不吃掉释放后的首次重试机会。
    assert!(last.is_none(), "estop 拒绝不得盖章节流时间戳");

    // 释放后同刻重试：立即放行并盖章。
    assert!(super::park_sweep_gate(
        false,
        &mut last,
        base,
        std::time::Duration::from_secs(10)
    ));
    assert_eq!(last, Some(base));
}

#[test]
fn sweep_gate_throttle_window_boundaries() {
    let base = std::time::Instant::now();
    let mut last: Option<std::time::Instant> = None;
    let win = std::time::Duration::from_secs(10);

    // 首信号放行（无历史）。
    assert!(super::park_sweep_gate(false, &mut last, base, win));
    // 窗口内（+5s）拒绝。
    assert!(!super::park_sweep_gate(
        false,
        &mut last,
        base + std::time::Duration::from_secs(5),
        win
    ));
    // 恰好等于窗口（+10s）：>= 语义放行。
    assert!(super::park_sweep_gate(false, &mut last, base + win, win));
    // 盖章推进到 base+win 后，窗口内再拒。
    assert!(!super::park_sweep_gate(
        false,
        &mut last,
        base + win + std::time::Duration::from_secs(3),
        win
    ));
}

/// release watcher 链路：estop 停车（Issue 维度入队）→ watcher 订阅 →
/// release → 队列 drain（复评 spawn 后 loop 未就绪诚实跳过，不触 LLM）。
#[tokio::test]
async fn estop_release_watcher_drains_parked_queue() {
    let (deps, dir) = review_deps("estop-release-watcher");
    let issue = issue_in_review(&deps.store, "释放恢复", "", "交付");

    // 急停中评审 → 停车入队。
    deps.estop.trigger();
    let reviewed = super::review_issue(&deps, issue.id, super::ReviewCtx::first_stage())
        .await
        .unwrap();
    assert!(!reviewed);
    assert_eq!(
        deps.estop_parked.lock().unwrap().len(),
        1,
        "释放前停车队列应有 1 条"
    );

    // watcher 订阅后释放 → 队列必须被 drain（路由复评）。
    super::spawn_estop_resume_watcher(deps.clone());
    deps.estop.release();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if deps.estop_parked.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        deps.estop_parked.lock().unwrap().is_empty(),
        "release 后 watcher 必须 drain 停车队列"
    );

    // 再次急停-停车-释放：watcher 持续存活（多轮恢复）。
    deps.estop.trigger();
    let reviewed = super::review_issue(&deps, issue.id, super::ReviewCtx::first_stage())
        .await
        .unwrap();
    assert!(!reviewed);
    deps.estop.release();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if deps.estop_parked.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        deps.estop_parked.lock().unwrap().is_empty(),
        "第二轮 release 也必须 drain"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ===== 项目收口聚合下钻 + 转人工评论去重（双端真机根修）=====

/// 项目收口的锚点实核文本必须含叶子子单的交付评论：worker 交付落在子单、
/// 父单自身无 Delivery 时，聚合下钻后 `re:` 锚点应 PASS（进入 LLM 臂；loop
/// 未就绪 → 诚实跳过返回 false），不得再对空 summary 短路 FAIL 转人工
/// （旧实现聚合到空集的症状：三条锚点对「（无结构化交付汇报）」全败）。
#[tokio::test]
async fn project_anchor_check_reads_leaf_subissue_deliveries() {
    use nemesis_board::{Actor, CommentType, IssueStatus, NewComment, NewIssue};

    let (deps, _ws) = review_deps("project-agg-drill");
    // 项目收口评审受 auto_close_project 闸（默认关）——测试显式开闸，
    // 保证走的是锚点检查链而非 config 闸提前返回（否则断言假绿）。
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_review":true,"review":{"auto_close_project":true}}}"#,
    )
    .unwrap();
    let reviewer = Actor::agent("node-a");
    let project = deps
        .store
        .create_project(
            "聚合下钻",
            "d",
            None,
            "",
            "[CHECK] re:叶子交付关键词XYZ",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    // 顶层父单：挂项目、推到 done（收口前置条件）、无任何 Delivery。
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "父单".into(),
            description: String::new(),
            priority: 2,
            creator: reviewer.clone(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::Done, &reviewer)
        .unwrap();

    // 叶子子单：交付评论含项目级锚点关键词（真实数据流：交付在叶子）。
    let sub = deps
        .store
        .create_issue(NewIssue {
            title: "子单".into(),
            description: String::new(),
            priority: 2,
            creator: reviewer.clone(),
            parent_issue_id: Some(parent.id),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: sub.id,
            author: Actor::agent("node-b"),
            content: "## 结论\n完成，产出叶子交付关键词XYZ。".into(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    let reviewed = super::review_project_completion(&deps, project.id)
        .await
        .expect("项目收口评审必须闭环不报错");
    // 锚点 PASS → 进 LLM 臂 → moderator_loop 未就绪 → 诚实跳过（非 FAIL
    // 闭环；FAIL 会返回 Ok(true)）。
    assert!(
        !reviewed,
        "锚点应 PASS 并止于 LLM 未就绪跳过（非短路 FAIL）"
    );

    // 无收口失败评论、无 escalate 审计——聚合下钻生效的直接证据。
    let comments = deps.store.list_comments(parent.id).unwrap();
    assert!(
        !comments.iter().any(|c| c.content.contains("收口验收 FAIL")),
        "父单不得出现收口失败评论（锚点应已 PASS）"
    );
    let audit = deps
        .store
        .list_recent_activity(100, Some("project_escalate_human"))
        .unwrap_or_default();
    assert!(
        !audit.iter().any(|d| d.activity.issue_id == parent.id),
        "不得落 project_escalate_human 审计"
    );
    let _ = std::fs::remove_dir_all(&_ws);
}

/// 反向护栏 + 评论去重：交付真缺关键词 → 锚点 FAIL 短路 → 转人工评论落
/// 库，且每条失败锚点在评论中只出现一次（gap/reasons 双拼根修）。
#[tokio::test]
async fn project_anchor_fail_escalates_with_deduped_comment() {
    use nemesis_board::{Actor, CommentType, IssueStatus, NewComment, NewIssue};

    let (deps, _ws) = review_deps("project-agg-dedup");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_review":true,"review":{"auto_close_project":true}}}"#,
    )
    .unwrap();
    let reviewer = Actor::agent("node-a");
    let project = deps
        .store
        .create_project(
            "去重",
            "d",
            None,
            "",
            "[CHECK] re:不存在关键词XYZ",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "父单".into(),
            description: String::new(),
            priority: 2,
            creator: reviewer.clone(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::Done, &reviewer)
        .unwrap();

    let sub = deps
        .store
        .create_issue(NewIssue {
            title: "子单".into(),
            description: String::new(),
            priority: 2,
            creator: reviewer.clone(),
            parent_issue_id: Some(parent.id),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: sub.id,
            author: Actor::agent("node-b"),
            content: "## 结论\n完成。".into(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();
    // 实单全集资格口径（BUG 2026-12-01）：子单未 done 会在防御复核被诚实
    // 挡住（不到锚点短路）——本用例验证锚点短路，夹具先补齐子单闭环。
    deps.store
        .transition_issue(sub.id, IssueStatus::Done, &reviewer)
        .unwrap();

    let reviewed = super::review_project_completion(&deps, project.id)
        .await
        .expect("锚点短路 FAIL 必须闭环不报错");
    assert!(reviewed, "短路 FAIL 应完成闭环（转人工）");

    let comments = deps.store.list_comments(parent.id).unwrap();
    let esc = comments
        .iter()
        .find(|c| c.content.contains("收口验收未定案"))
        .expect("必须有转人工评论");
    assert_eq!(
        esc.content.matches("[CHECK] re:不存在关键词XYZ").count(),
        1,
        "失败锚点在转人工评论中只允许出现一次（gap/reasons 双拼根修）:\n{}",
        esc.content
    );
    let _ = std::fs::remove_dir_all(&_ws);
}

/// gap 非空时 reasons 不重复渲染；gap 空（LLM 未填差距）reasons 照常兜底。
#[test]
fn reasons_skipped_when_gap_carries_details() {
    let mk = |gap: &str| nemesis_board::ReviewOutput {
        verdict: nemesis_board::ReviewVerdict::Fail,
        reasons: vec!["锚点失败: [CHECK] re:x — 未命中".into()],
        gap: gap.to_string(),
        gap_kind: None,
        experience: None,
        need_evidence: None,
        evidence_request: None,
        criteria: Vec::new(),
        unknowns: Vec::new(),
        gap_closure: Vec::new(),
        intent_anchor_coarse: None,
        anchor_question: None,
        split_vote: false,
        scope_expansions: Vec::new(),
    };
    let mut c1 = String::from("head");
    super::append_reasons_unless_gapped(&mut c1, &mk("客观锚点检查失败（明细在场）"));
    assert!(!c1.contains("理由："), "gap 明细在场时不得再拼 reasons");
    let mut c2 = String::from("head");
    super::append_reasons_unless_gapped(&mut c2, &mk(""));
    assert!(c2.contains("理由："), "gap 空时 reasons 是唯一理由来源");
}

// ---------- P2A 能力类失败保护（根修） ----------

/// 构造一条最小评论（latest_fail_class 只看 content）。
fn p2a_comment(content: &str) -> nemesis_board::Comment {
    nemesis_board::Comment {
        id: 1,
        issue_id: 1,
        author: nemesis_board::Actor::agent("node-b"),
        content: content.to_string(),
        parent_id: None,
        ctype: nemesis_board::CommentType::Comment,
        created_at: 0,
    }
}

/// ⛔ 失败评论形态（gateway.rs write_back_board_dispatch 唯一写入点）。
fn worker_fail_comment(response: &str, fail_class: &str) -> String {
    format!("⛔ worker 汇报失败：\n\n{response}\n\nfail_class: {fail_class}")
}

#[test]
fn p2a_latest_fail_class_extracts_known_marker() {
    let c = vec![p2a_comment(&worker_fail_comment(
        "工具参数校验连续失败 2 次，已停止重试。最近工具：'write_file'。",
        "validation_budget",
    ))];
    assert_eq!(latest_fail_class(&c), Some("validation_budget"));
}

#[test]
fn p2a_latest_fail_class_scans_newest_first() {
    // 列表顺序 = 落库时间序（旧→新）；重派轮次取最新失败分类。
    let old = p2a_comment(&worker_fail_comment(
        "Error: request timed out",
        "llm_timeout",
    ));
    let new = p2a_comment(&worker_fail_comment(
        "工具参数校验连续失败 2 次…",
        "validation_budget",
    ));
    assert_eq!(
        latest_fail_class(&[old.clone(), new.clone()]),
        Some("validation_budget"),
        "最新评论在后（rev 扫描）"
    );
    assert_eq!(latest_fail_class(&[new, old]), Some("llm_timeout"));
}

#[test]
fn p2a_latest_fail_class_rejects_unknown_and_forged_values() {
    // 未知类值不认（防 worker 文本 / 人工评论误触发闸门）。
    let forged = vec![p2a_comment("fail_class: totally_made_up")];
    assert_eq!(latest_fail_class(&forged), None);
    // 非行首出现的标记不认（必须 trim 后整行匹配前缀）。
    let inline = vec![p2a_comment("说明：见 fail_class: validation_budget 一行")];
    assert_eq!(latest_fail_class(&inline), None);
}

#[test]
fn p2a_latest_fail_class_none_without_marker() {
    let plain = vec![p2a_comment("交付完成"), p2a_comment("❌ agent 验收未通过")];
    assert_eq!(latest_fail_class(&plain), None);
    assert_eq!(latest_fail_class(&[]), None);
}

// ---------- 批4-1 结构化落列（评论去 IPC 化）：列优先收口 ----------

/// 最小派发行（resolve_latest_fail_class 只看 fail_class 列与位置）。
fn v31_dispatch_row(
    task_id: &str,
    fail_class: Option<&str>,
) -> nemesis_board::models::DispatchRecord {
    nemesis_board::models::DispatchRecord {
        task_id: task_id.into(),
        issue_id: 1,
        worker_id: "node-b".into(),
        state: "dispatched".into(),
        dispatched_at: 0,
        completed_at: None,
        generation: 0,
        fail_class: fail_class.map(|s| s.into()),
        gap_kind: None,
        gaps_json: None,
    }
}

#[test]
fn v31_resolve_latest_fail_class_column_is_authoritative() {
    // 列在手即权威：列值与评论标记行不同 → 列胜（不做评论回扫——
    // 旧轮次失败类不复活）；列在手 + 无评论 → 列仍出值。
    let d = [v31_dispatch_row("t1", Some("llm_timeout"))];
    let c = vec![p2a_comment(&worker_fail_comment(
        "参数校验失败",
        "validation_budget",
    ))];
    assert_eq!(
        resolve_latest_fail_class(&d, &c),
        Some("llm_timeout"),
        "列优先于评论标记行"
    );
    assert_eq!(resolve_latest_fail_class(&d, &[]), Some("llm_timeout"));
}

#[test]
fn v31_resolve_latest_fail_class_null_column_falls_back_to_comments() {
    // 列缺席（升级前旧单据 / 未终结行）→ 评论标记行 parse 回落（旧行为，
    // 零迁移过渡）；空派发列表同回落。
    let d = [v31_dispatch_row("t1", None)];
    let c = vec![p2a_comment(&worker_fail_comment(
        "参数校验失败",
        "validation_budget",
    ))];
    assert_eq!(resolve_latest_fail_class(&d, &c), Some("validation_budget"));
    assert_eq!(
        resolve_latest_fail_class(&[], &c),
        Some("validation_budget")
    );
}

#[test]
fn v31_resolve_latest_fail_class_unknown_column_value_is_none() {
    // 列是传输不做值域校验，白名单语义在消费端：列值不在 KNOWN = None，
    // 且不回退评论（守卫合成值 delivery_guard_terminal_text 是权威失败
    // 形态——回退旧轮次分类会让守卫 trip 后策略被旧类值劫持）。
    let d = [v31_dispatch_row("t1", Some("delivery_guard_terminal_text"))];
    let c = vec![p2a_comment(&worker_fail_comment(
        "参数校验失败",
        "validation_budget",
    ))];
    assert_eq!(resolve_latest_fail_class(&d, &c), None);
    // 伪造列值同样 None（列写入面受控，双保险不回退）。
    let d2 = [v31_dispatch_row("t1", Some("totally_made_up"))];
    assert_eq!(resolve_latest_fail_class(&d2, &c), None);
}

/// 批4（4-3 配套）：写回终结即落列——成功写回 / 未分类失败的行落
/// **空串权威值**（不留 NULL）。消费端列非 NULL 即不做评论回扫 →
/// 历史轮次失败类不复活。修前形态：成功写回不落列（NULL）→ 回落
/// 评论回扫 → 冻结类失败（token_budget / security_denied）人工处置
/// 后，新一轮**已交付**的评审 FAIL 被旧类名再冻结一次（单据从此每次
/// 质量返工都被旧类名劫持停车，评论删不掉 = 永久卡死）。
#[test]
fn v31_delivered_or_unclassified_round_does_not_resurrect_stale_fail_class() {
    // 修前形态自证：最新行留 NULL → 回落评论回扫 → 旧类名复活。
    let stale_rows = [
        v31_dispatch_row("t1", Some("token_budget")),
        v31_dispatch_row("t2", None),
    ];
    let c = vec![p2a_comment(&worker_fail_comment(
        "会话预算耗尽",
        "token_budget",
    ))];
    assert_eq!(
        resolve_latest_fail_class(&stale_rows, &c),
        Some("token_budget"),
        "NULL 行回落评论是旧单据过渡语义（修前复活路径自证）"
    );

    // 修后：第二轮已交付（写回面落空串）→ 无失败分类，旧类名不复活。
    let delivered_rows = [
        v31_dispatch_row("t1", Some("token_budget")),
        v31_dispatch_row("t2", Some("")),
    ];
    assert_eq!(
        resolve_latest_fail_class(&delivered_rows, &c),
        None,
        "已交付轮次不得被历史轮次冻结类名劫持"
    );

    // 未分类失败（写回面落空串）同样不被旧轮次类名顶替。
    let llm_c = vec![p2a_comment(&worker_fail_comment(
        "request timed out",
        "llm_timeout",
    ))];
    let unclassified_rows = [
        v31_dispatch_row("t1", Some("llm_timeout")),
        v31_dispatch_row("t2", Some("")),
    ];
    assert_eq!(
        resolve_latest_fail_class(&unclassified_rows, &llm_c),
        None,
        "未分类失败走无分类预算逻辑，不被旧轮次瞬态类名顶替"
    );
}

#[test]
fn p2a_fail_class_policy_and_hints_contract() {
    // ② b：分类→重派策略映射矩阵（全值钉死——分类存在时映射表优先于
    // 纯预算逻辑）；每类都有对应的人工处置建议。
    let matrix: [(&str, FailClassPolicy); 13] = [
        ("validation_budget", FailClassPolicy::CapabilitySwitch),
        ("llm_timeout", FailClassPolicy::TransientRetry),
        ("llm_failure", FailClassPolicy::TransientRetry),
        ("llm_rate_limit", FailClassPolicy::TransientRetry),
        ("empty_result", FailClassPolicy::TransientRetry),
        ("escalation", FailClassPolicy::CapabilitySwitch),
        ("token_budget", FailClassPolicy::Freeze),
        ("mandate_violation", FailClassPolicy::CapabilitySwitch),
        ("exec_failed", FailClassPolicy::CapabilitySwitch),
        ("environmental", FailClassPolicy::SwitchNode),
        ("resource_conflict", FailClassPolicy::SwitchNode),
        ("unknown_side_effect", FailClassPolicy::Freeze),
        // 批3：安全拦截 = 策略墙（重派必再拦），unlimited 不豁免。
        ("security_denied", FailClassPolicy::Freeze),
    ];
    for (fc, want) in matrix {
        assert_eq!(redispatch_policy(fc), want, "fail_class {fc} 映射漂移");
    }
    let hint_budget = capability_fail_hint("validation_budget");
    assert!(
        hint_budget.contains("probe") && hint_budget.contains("set-tier"),
        "validation_budget 建议应含 probe/set-tier 指引: {hint_budget}"
    );
    let hint_esc = capability_fail_hint("escalation");
    assert!(
        hint_esc.contains("改写任务") || hint_esc.contains("换一种思路"),
        "escalation 建议应含改写/换思路指引: {hint_esc}"
    );
    // ② 新闸类别的 hint 必有具体指引（映射新增闸类别 = hint 必有对应条目）。
    let hint_env = capability_fail_hint("environmental");
    assert!(
        hint_env.contains("换节点"),
        "environmental 建议应含换节点: {hint_env}"
    );
    let hint_res = capability_fail_hint("resource_conflict");
    assert!(
        hint_res.contains("错峰") && hint_res.contains("换节点"),
        "resource_conflict 建议应含错峰/换节点: {hint_res}"
    );
    let hint_mandate = capability_fail_hint("mandate_violation");
    assert!(
        hint_mandate.contains("mandate") || hint_mandate.contains("授权"),
        "mandate_violation 建议应含授权面指引: {hint_mandate}"
    );
    let hint_unknown = capability_fail_hint("unknown_side_effect");
    assert!(
        hint_unknown.contains("副作用") || hint_unknown.contains("影响"),
        "unknown_side_effect 建议应含副作用/影响面指引: {hint_unknown}"
    );
    // 批3：安全拦截建议应含拦截合理性裁决指引（误伤调策略 / 合理不绕行）。
    let hint_deny = capability_fail_hint("security_denied");
    assert!(
        hint_deny.contains("拦截") && hint_deny.contains("deny") || hint_deny.contains("策略"),
        "security_denied 建议应含拦截裁决指引: {hint_deny}"
    );
    // 未知类走兜底（非空即可读）。
    assert!(!capability_fail_hint("exec_failed").is_empty());
    assert!(!capability_fail_hint("some_unknown_class").is_empty());
}

#[test]
fn p2a_latest_fail_class_recognizes_aor_batch1b_classes() {
    // ② b：三类新值进 KNOWN 白名单（防伪造面同步收口——识别即进
    // redispatch_policy 映射，冻结类直接停车）。
    for fc in ["environmental", "resource_conflict", "unknown_side_effect"] {
        let c = vec![p2a_comment(&worker_fail_comment("现象描述", fc))];
        assert_eq!(latest_fail_class(&c), Some(fc), "新类值 {fc} 必须被认出");
    }
}

#[test]
fn batch3_security_denied_class_roundtrip() {
    // 批3：security_denied 进 KNOWN 白名单且映射 Freeze——worker 侧
    // resolve_fail_class 产出与 A 端识别/策略映射双端同收口。
    let c = vec![p2a_comment(&worker_fail_comment(
        "检测到循环无法打破：安全拦截",
        "security_denied",
    ))];
    assert_eq!(latest_fail_class(&c), Some("security_denied"));
    assert_eq!(
        redispatch_policy("security_denied"),
        FailClassPolicy::Freeze
    );
}

/// 单节点历史 + 能力类失败（validation_budget）：非无限模式不盲重派，
/// 先总监后人工（批 5 接总监：穷尽 → 按本臂语境停车 + 审计留痕），
/// 状态保持 in_review。
#[tokio::test]
async fn p2a_capability_fail_blocks_blind_same_target_redispatch() {
    use nemesis_board::{CommentType, IssueStatus, NewComment};

    let (deps, ws) = review_deps("p2a-cap-block");
    // re: 失败锚点（远端派发合法形态， 拓扑硬闸不拦）——闸的拦截效果
    // 由此可完全归因于能力类失败保护，而非拓扑硬闸误伤。
    let issue = issue_in_review(
        &deps.store,
        "能力失败保护",
        "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );
    // 批 5 接总监：装配 moderator loop（总监判不可达成 → 穷尽停车）。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "差距"),
        }),
    );
    deps.store
        .insert_dispatch(
            "task-p2a-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-p2a-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    // worker 失败回报（gateway writeback 形态）：⛔ 评论尾带 fail_class 标记行。
    deps.store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: worker_fail_comment(
                "工具参数校验连续失败 2 次，已停止重试。",
                "validation_budget",
            ),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("能力类失败闸必须闭环不报错");
    assert!(reviewed);

    // 同目标（单节点历史）+ 能力类失败 → 不发车：派发数不涨，状态保持 in_review。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "能力类失败 + 同目标：禁止盲重派"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview
    );
    // 转人工评论带 fail_class 与处置建议；闸在 ❌ 重派评论之前生效。
    let comments = deps.store.list_comments(issue.id).unwrap();
    let guard = comments
        .iter()
        .find(|c| c.content.contains("能力类失败保护"))
        .expect("必须有保护性转人工评论");
    assert!(guard.content.contains("validation_budget"));
    assert!(guard.content.contains("set-tier"), "处置建议应含档位指引");
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("❌ agent 验收未通过")),
        "闸在 ❌ 重派评论之前生效，不得再落重派意见"
    );
    // 审计留痕：穷尽停车 terminal_close 先记一行（director_exhausted），
    // Parked 后补记原臂 escalate_human 行——取最新行断言原臂语义（批 3
    // 审计映射契约）。
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .rev()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(details.contains("escalate_human"), "{details}");
    assert!(details.contains("capability_fail_same_target"), "{details}");
    // 总监前置痕迹：穷尽 terminal 行 + 🎩 穷尽评论 + 停车档案保原臂
    // stop_kind（ArmSpec 透传）。
    assert!(
        audit.iter().any(|a| {
            a.action == "auto_decide"
                && a.details
                    .as_deref()
                    .unwrap_or("")
                    .contains("director_exhausted")
        }),
        "总监穷尽 terminal 行必须在场"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("🎩 技术总监穷尽")),
        "总监穷尽评论必须在场"
    );
    let raw = std::fs::read_to_string(nemesis_board::handoff::handoff_path(&ws, &issue.number))
        .expect("停车档案必须落盘");
    let doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc["stop_kind"], "capability_fail", "档案保原臂 stop_kind");
    assert_eq!(doc["suggested_action"], "redispatch");
    // 转人工清账（BUG-20261120-024 回归锁）：能力类停车必须清熔断账本
    // （fail_streak.rs 不变量「非重派终态清账」）——resume_entry 指引的
    // review.retrigger 复评不清账，残留计数会把人工修好后的同签名再败
    // 推到「同因熔断」误报（未重派的停车轮被当作无收敛重派轮计数）。
    assert_eq!(
        fail_streak_ledger_count(&deps.workspace, issue.id),
        None,
        "能力类转人工后账本必须已清（非重派终态清账不变量）"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 换节点臂命中（批 5 门禁）：能力类失败（validation_budget）+ 候选池有
/// 未用节点 → gate 放行（target_switched），不停车不亮人工牌，走正常
/// 换节点重派（🔁 评论 + 发车新节点）。与单节点臂（上一测）合成两臂
/// 完整覆盖：有节点换节点，无节点总监前置。
#[tokio::test]
async fn p2a_capability_fail_with_fresh_node_switches_instead_of_parking() {
    use nemesis_board::{CommentType, IssueStatus, NewComment};

    let (deps, _ws) = review_deps("p2a-cap-switch");
    // 在线候选：node-b（rpc_port 非 0 过闸）——历史只有 node-c，ranked
    // 换人池过滤后 switch 候选 = node-b。
    deps.cluster.handle_discovered_node(
        "node-b",
        "Node-B",
        vec!["127.0.0.1".to_string()],
        19013,
        "worker",
        "development",
        vec![],
        vec![],
        "standard",
    );
    let issue = issue_in_review_cluster(
        &deps.store,
        "能力失败换节点",
        "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );
    // 连续 2 轮同 worker node-c（DONE）→ pick 预判 Switch（排除历史）。
    seed_dispatch(&deps.store, "t-p2a-sw-1", issue.id, "node-c");
    seed_dispatch(&deps.store, "t-p2a-sw-2", issue.id, "node-c");
    // worker 失败回报带能力类标记（gateway writeback 形态）。
    deps.store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-c"),
            content: worker_fail_comment(
                "工具参数校验连续失败 2 次，已停止重试。",
                "validation_budget",
            ),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("换节点臂发车闭环");
    assert!(reviewed);

    // 不亮人工牌：能力类保护评论缺席（gate 被换节点预判放行）。
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("能力类失败保护")),
        "换节点臂命中不得触发能力类停车保护"
    );
    // 🔁 换节点评论 + 发车新节点。
    let sw = comments
        .iter()
        .find(|c| c.content.contains("换节点执行"))
        .expect("🔁 换节点评论必须在场");
    assert!(
        sw.content.contains("node-b"),
        "评论带新目标: {}",
        sw.content
    );
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    assert_eq!(dispatches.len(), 3, "换节点臂照常发车");
    assert_eq!(dispatches.last().unwrap().worker_id, "node-b");
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress,
        "换节点重派 = 单据继续流转（非停车）"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 读熔断账本中某单的计数（None = 无条目/文件缺失——清账后的形态）。
fn fail_streak_ledger_count(workspace: &std::path::Path, issue_id: i64) -> Option<u32> {
    let raw = std::fs::read_to_string(workspace.join("board").join("fail_streaks.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    v.get("issues")?
        .get(issue_id.to_string())?
        .get("count")
        .and_then(|c| c.as_u64())
        .map(|c| c as u32)
}

/// 预算超限转人工清账（BUG-20261120-024 回归锁，与能力类臂同不变量）：
/// resume_entry 指引「调大 board.budget.* 后 retrigger 复评」，复评不清账
/// 时旧计数会把调预算后的正常重派轮提前推到「同因熔断」。
#[tokio::test]
async fn budget_breach_escalation_clears_fail_streak_ledger() {
    use nemesis_board::IssueStatus;

    let (deps, _ws) = review_deps("budget-breach-clear");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"max_redispatch": 9, "budget": {"max_total_redispatch": 1}}}"#,
    )
    .unwrap();
    let issue = issue_in_review(
        &deps.store,
        "预算超限清账",
        "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );
    // 2 条完结派发行：全链计数 2 > max_total_redispatch=1 → 发车前预算闸
    // 停车（无 fail_class 评论 → 能力类/冻结闸不拦，臂序在预算闸之前）。
    for tid in ["task-bb-1", "task-bb-2"] {
        deps.store
            .insert_dispatch(
                tid,
                issue.id,
                "node-b",
                &nemesis_board::Actor::agent("node-a"),
            )
            .unwrap();
        deps.store
            .finish_dispatch(tid, nemesis_board::models::dispatch_state::DONE)
            .unwrap();
    }
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("预算超限停车必须闭环不报错");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "预算超限停车保持 in_review"
    );
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        2,
        "预算超限停车不发车"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("自动重派预算超限")),
        "必须有预算超限停车评论：{comments:?}"
    );
    // 转人工清账：预算停车后账本无本单条目。
    assert_eq!(
        fail_streak_ledger_count(&deps.workspace, issue.id),
        None,
        "预算超限转人工后账本必须已清（非重派终态清账不变量）"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 重派目标决策失败转人工清账（BUG-20261120-024 回归锁，无派发历史手工单
/// 形态）：pick_redispatch_target Err（无历史派发记录）→ ⛔ 转人工，账本
/// 必须同步清（人工派发/复评后不被旧计数推到误熔断）。
#[tokio::test]
async fn target_pick_failed_escalation_clears_fail_streak_ledger() {
    use nemesis_board::IssueStatus;

    let (deps, _ws) = review_deps("target-pick-fail-clear");
    // 零派发历史（手工转入 in_review）+ 锚点 FAIL → round=0 仍在预算内
    // 走 Redispatch，pick 无历史记录 Err → target_pick_failed 停车。
    let issue = issue_in_review(
        &deps.store,
        "目标决策失败清账",
        "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("目标决策失败停车必须闭环不报错");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "目标决策失败停车保持 in_review"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("确定重派目标失败")),
        "必须有目标决策失败停车评论：{comments:?}"
    );
    // 转人工清账：停车后账本无本单条目（记账臂在 pick 之前已 +1，
    // 不清则残留）。
    assert_eq!(
        fail_streak_ledger_count(&deps.workspace, issue.id),
        None,
        "目标决策失败转人工后账本必须已清（非重派终态清账不变量）"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// unlimited_mode 契约（无条件流转，estop 是保险丝）：能力类失败 + 同目标
/// 仅 WARN 留痕继续，照常发车。
#[tokio::test]
async fn p2a_capability_fail_unlimited_mode_warns_but_continues() {
    use nemesis_board::{CommentType, NewComment};

    let (deps, _ws) = review_deps("p2a-cap-unlimited");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true}}"#,
    )
    .unwrap();
    let issue = issue_in_review(
        &deps.store,
        "能力失败保护（无限模式）",
        "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );
    deps.store
        .insert_dispatch(
            "task-p2a-2",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-p2a-2", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: worker_fail_comment(
                "检测到循环无法打破：exec 已 6 次报相同错误…",
                "escalation",
            ),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("unlimited WARN 路径必须闭环不报错");
    assert!(reviewed);

    // WARN 评论在场 + 照常发车（派发数 2）。
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("能力类失败") && c.content.contains("仅告警继续")),
        "必须有 unlimited WARN 评论: {:?}",
        comments
            .iter()
            .map(|c| c.content.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        2,
        "unlimited_mode 契约：告警继续（estop 是保险丝）"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// ② b：冻结类失败（unknown_side_effect）——即使 unlimited_mode 也
/// 停车不重派（unlimited 放大的是重派次数，不是副作用知情权；与能力类
/// unlimited WARN-继续形成判别面）。
#[tokio::test]
async fn p2a_freeze_class_blocks_even_in_unlimited_mode() {
    use nemesis_board::{CommentType, IssueStatus, NewComment};

    let (deps, _ws) = review_deps("p2a-freeze-unlimited");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true}}"#,
    )
    .unwrap();
    let issue = issue_in_review(
        &deps.store,
        "冻结类失败保护",
        "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );
    deps.store
        .insert_dispatch(
            "task-p2a-3",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-p2a-3", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: worker_fail_comment(
                "副作用不明：任务可能改写了共享配置，影响范围未评估。",
                "unknown_side_effect",
            ),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("冻结闸必须闭环不报错");
    assert!(reviewed);

    // 冻结评论在场 + 不发车（unlimited 也不豁免）+ 状态保持 in_review。
    let comments = deps.store.list_comments(issue.id).unwrap();
    let guard = comments
        .iter()
        .find(|c| c.content.contains("失败冻结保护"))
        .expect("必须有冻结保护评论");
    assert!(guard.content.contains("unknown_side_effect"));
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "冻结类失败：unlimited_mode 也不自动重派"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview
    );
    // 审计留痕：reason=fail_class_freeze。
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(details.contains("escalate_human"), "{details}");
    assert!(details.contains("fail_class_freeze"), "{details}");
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ----------：worker 循环升级标记 ----------

/// `detect_worker_loop_marker` 语义钉死：只认 worker 侧（kind=agent 且
/// id≠评审方）评论的行首标记；评审员/系统评论引用原文不触发（防自触发，
/// 同哲学）；缩进也算（trim_start 语义）；多次喊停取最后一条说明。
#[test]
fn worker_loop_marker_detection_semantics() {
    let dir = std::env::temp_dir().join(format!("nb-pr5-marker-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "标记语义单".into(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();

    // 无评论 → None。
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue.id, "node-a", None).unwrap(),
        None
    );

    // 评审员（node-a = 评审方自己）评论含标记 → 不触发（防自触发）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-a"),
            content: "差距：worker 声称 REDISPATCH_LOOP: 但未证实".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    // 系统评论含标记 → 不触发。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::system("board-review"),
            content: "REDISPATCH_LOOP: 系统注记也不算".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue.id, "node-a", None).unwrap(),
        None,
        "评审员/系统评论不得触发"
    );

    // worker 评论正文提及（非行首）→ 不触发。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "前缀提及 REDISPATCH_LOOP: 在行中间不算".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue.id, "node-a", None).unwrap(),
        None,
        "行中提及不算"
    );

    // worker 行首标记 → 触发；缩进也算；多次喊停取最后一条。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content:
                "## 结论\n仍失败\nREDISPATCH_LOOP: 第一轮喊停\n  REDISPATCH_LOOP: 并发窗口无法收敛"
                    .into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue.id, "node-a", None).unwrap(),
        Some("并发窗口无法收敛".to_string()),
        "行首/缩进算，取最后一条说明"
    );

    // 空 marker → 占位说明。
    let issue2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "空标记单".into(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue2.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "REDISPATCH_LOOP:".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue2.id, "node-a", None).unwrap(),
        Some("（无说明）".to_string())
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 轮次绑定语义（死循环根修）：`dispatched_before` 之后
/// 写入的 worker 标记才生效；最新派发之前的旧轮标记已由重派动作答复，
/// 不得阻塞换条件后的新轮（cutoff 用哨兵值验证，不依赖真实时钟）。
#[test]
fn worker_loop_marker_stale_after_redispatch() {
    let dir = std::env::temp_dir().join(format!("nb-pr5-marker-stale-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "旧标记轮次绑定单".into(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "REDISPATCH_LOOP: 旧轮喊停".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    // 无派发史（cutoff=None）→ 旧行为：标记生效。
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue.id, "node-a", None).unwrap(),
        Some("旧轮喊停".to_string())
    );
    // cutoff=极早（0）→ 全部评论都比派发新 → 生效。
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue.id, "node-a", Some(0)).unwrap(),
        Some("旧轮喊停".to_string())
    );
    // cutoff=极晚（i64::MAX）→ 最新派发之后无新评论 → 旧轮标记不再生效。
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue.id, "node-a", Some(i64::MAX)).unwrap(),
        None,
        "最新派发之前的旧轮标记已由重派答复，不得阻塞新轮"
    );
    // 新轮内 worker 再喊停（时间在 cutoff 之后）→ 新标记生效。
    // 注：store 层 created_at 取真实时钟，必然 > 0；用 cutoff=0 代表
    // 「派发发生在任意评论之前」的极端形态已覆盖过滤分支本身。
    let _ = std::fs::remove_dir_all(&dir);
}

/// 批3 安全拦截证据扫描语义钉死：只认 worker 侧（kind=agent 且 id≠评审方）
/// 评论中含 deny 签名（`⛔ SECURITY BLOCKED`）的行；评审员/系统/管理员
/// 评论引用不触发（防自触发，同 detect_worker_loop_marker 哲学）；
/// 纯文本提及（无 emoji）不命中；同行去重。
#[test]
fn security_denial_evidence_scan_semantics() {
    let dir = std::env::temp_dir().join(format!("nb-batch3-deny-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "安全拦截证据单".into(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();

    // 无评论 → 空。
    assert!(
        super::security_denial_evidence(&store, issue.id, "node-a", None)
            .unwrap()
            .is_empty()
    );

    // 评审员（node-a = 评审方自己）评论引用签名 → 不触发（防自触发：
    // master 停车评论按契约要引用被拦原文，不得下轮自触发）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-a"),
            content: "差距：worker 报告 ⛔ SECURITY BLOCKED [layer:x|policy:y] 但未证实".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    // 管理员评论含签名 → 不触发（人在场可直接行动，不需要停车臂）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::admin("ops"),
            content: "我看到了 ⛔ SECURITY BLOCKED [layer:x|policy:y]，正在处理".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    assert!(
        super::security_denial_evidence(&store, issue.id, "node-a", None)
            .unwrap()
            .is_empty(),
        "评审员/管理员评论不得触发"
    );

    // worker 交付评论含 deny 行 → 命中（success-with-deny 温和报告形态：
    // worker 按 deny 反馈告知后正常交付）。
    let deny_line = "⛔ SECURITY BLOCKED [layer:command|policy:deny_list] exec: rm -rf build/";
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: format!("## 结论\n执行期间安全策略拦截了一次命令：\n{deny_line}\n已跳过该步骤，其余交付完成。"),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    let ev = super::security_denial_evidence(&store, issue.id, "node-a", None).unwrap();
    assert_eq!(ev, vec![deny_line.to_string()], "deny 行原文提取");

    // worker 再补一条逐字重复同一 deny 行 → 去重不重复计（去重按整行
    // trim 后比对；句中引用属不同行，各自成证据——保守多留不丢证）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: format!("补充说明\n{deny_line}"),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    let ev2 = super::security_denial_evidence(&store, issue.id, "node-a", None).unwrap();
    assert_eq!(ev2.len(), 1, "逐字重复行去重");

    // 纯文本提及（无 emoji）→ 不命中（收窄 grep 结果引用误报面）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "源码里有 SECURITY BLOCKED 字面量常量".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    assert_eq!(
        super::security_denial_evidence(&store, issue.id, "node-a", None)
            .unwrap()
            .len(),
        1,
        "无 emoji 的纯文本提及不算证据"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 批3 证据行 cap（超 4 行取最新 4 行防刷屏）与轮次绑定（哨兵值验证，
/// 同 worker_loop_marker_stale_after_redispatch 形态）。
#[test]
fn security_denial_evidence_cap_and_round_binding() {
    let dir = std::env::temp_dir().join(format!("nb-batch3-deny-cap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "证据 cap 单".into(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    // 单条评论 6 行不同 deny 行 → 只保留最新 4 行（保序 l3..l6）。
    let lines: Vec<String> = (1..=6)
        .map(|i| format!("⛔ SECURITY BLOCKED [layer:command|policy:p{i}] exec: cmd-{i}"))
        .collect();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: lines.join("\n"),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    let ev = super::security_denial_evidence(&store, issue.id, "node-a", None).unwrap();
    assert_eq!(ev.len(), 4, "cap 4 行防刷屏");
    assert_eq!(ev[0], lines[2], "超限取最新 4 行（保序）");
    assert_eq!(ev[3], lines[5]);

    // 轮次绑定：哨兵验证。None/Some(0) = 扫全量 → 命中；
    // Some(i64::MAX) = 最新派发之后无新评论 → 旧轮证据不再阻塞新轮。
    assert_eq!(
        super::security_denial_evidence(&store, issue.id, "node-a", None)
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        super::security_denial_evidence(&store, issue.id, "node-a", Some(0))
            .unwrap()
            .len(),
        4
    );
    assert!(
        super::security_denial_evidence(&store, issue.id, "node-a", Some(i64::MAX))
            .unwrap()
            .is_empty(),
        "最新派发之前的旧轮证据已由重派答复，不得阻塞新轮"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// success-with-deny 交付评论（无 fail_class 标记行）不触发任何特殊
/// 处置臂：锚点 FAIL → 既有决策表正常重派流转（基线语义——拦截反馈由
/// worker 侧重试消化，评审面只认锚点与 verdict）。
#[tokio::test]
async fn security_denial_comment_flows_normal_redispatch() {
    use nemesis_board::{CommentType, IssueStatus, NewComment};

    let (deps, _ws) = review_deps("batch3-deny-park");
    let issue = issue_in_review(
        &deps.store,
        "安全拦截停车",
        "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );
    deps.store
        .insert_dispatch(
            "task-batch3-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-batch3-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    // success-with-deny 交付评论（无 fail_class 标记）。
    deps.store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "## 结论\n执行期间安全策略拦截了一次命令：\n⛔ SECURITY BLOCKED [layer:command|policy:deny_list] exec: rm -rf build/\n已跳过该步骤，其余交付完成。".to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("deny 交付评论不得破坏评审闭环");
    assert!(reviewed);

    // 正常 FAIL 重派流转：发车、转 in_progress，无特殊处置评论。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        2,
        "deny 文本不触发特殊臂 → 正常 FAIL 重派"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("redispatch")
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("⛔ 终局收口") || c.content.contains("🛑")),
        "deny 文本不得触发终局/停车臂: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 评审窗口锚 = max(最新派发, 最新恢复动作系统评论)（NB-49 死循环根修
/// 二段）：`review.retrigger` / `board.resume` 续做收口**不产生新派发行**
/// ——只按 dispatched_at 取窗时，人工处置（复评/续做）后重评窗口不推进，
/// 旧轮 worker 升级声明永久命中 → 二次停车死循环。恢复动作评论时刻是
/// 更晚的处置锚，处置后的重评从处置时刻起算新轮。
#[test]
fn review_window_cut_advances_past_recovery_action() {
    let dir = std::env::temp_dir().join(format!("nb-wcut-recovery-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "窗口锚推进单".into(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    // 无派发无恢复 = None（旧行为）。
    let dispatches = store.list_dispatches(issue.id).unwrap();
    assert_eq!(
        super::review_window_cut(&store, issue.id, &dispatches).unwrap(),
        None,
        "无派发史且无恢复动作 = 扫全量（旧行为）"
    );

    store
        .insert_dispatch(
            "task-wcut-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    // 旧轮 worker 升级声明（dispatch-only 旧窗口会命中）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "REDISPATCH_LOOP: 无法在不越权的情况下取得全绿".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    // created_at 是秒级精度（store::now = epoch 秒）：毫秒级 gap 几乎必然
    // 同秒，cut > dispatch_cut 断言只有 ~0.4% 概率碰上秒边界才成立（确定性
    // 假红实录：battery 与过滤跑两连红）。睡到下一秒边界 + 20ms 余量，保证
    // 恢复评论的 created_at 严格晚于派发所在秒（后续断言的排除语义是
    // `created_at < cut`，恢复锚同秒会连坐误含旧声明）。
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    std::thread::sleep(std::time::Duration::from_millis(
        1000 - (now_ms % 1000) + 20,
    ));
    // 人工恢复动作：续做收口系统评论（不产生新派发行——死循环根因形态）。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::system("board"),
            content: format!(
                "{} 续做结论：四门禁全绿。",
                nemesis_board::RECOVERY_RESUME_DONE
            ),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();

    let dispatches = store.list_dispatches(issue.id).unwrap();
    let dispatch_cut = dispatches.last().map(|d| d.dispatched_at);
    let cut = super::review_window_cut(&store, issue.id, &dispatches).unwrap();
    assert!(
        cut > dispatch_cut,
        "恢复动作晚于最新派发时窗口必须推进: cut={cut:?} dispatch={dispatch_cut:?}"
    );
    // 新窗口：旧轮声明不可见（不再二次停车）。
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue.id, "node-a", cut).unwrap(),
        None,
        "处置锚后的重评不得命中旧轮声明"
    );
    // 对照（回归面）：dispatch-only 旧窗口命中旧声明 = 修复前死循环形态。
    assert_eq!(
        super::detect_worker_loop_marker(&store, issue.id, "node-a", dispatch_cut).unwrap(),
        Some("无法在不越权的情况下取得全绿".to_string()),
        "对照：窗口不推进则旧声明永久命中（死循环根因）"
    );
    // 挑战块检测同窗口语义（同病同修，同一 cut 计算）。
    assert!(
        super::detect_challenge_block(&store, issue.id, "node-a", cut)
            .unwrap()
            .is_none(),
        "新窗口下无挑战块"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// worker 循环升级标记 + 挑战关闭 → 停车转人工（基线语义：执行方喊停
/// 是比失败计数更强的信号）。锚点 FAIL 短路提供确定性 verdict，全程无 LLM。
#[tokio::test]
async fn worker_loop_marker_parks_for_human() {
    use nemesis_board::{CommentType, IssueStatus, NewComment};

    let (deps, ws) = review_deps("pr5-loop-marker");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true, "challenge": {"enabled": false}}}"#,
    )
    .unwrap();
    // 总监穷尽适配（停车出口接总监批3）：锚点短路 verdict 不经 LLM，唯一
    // LLM 调用 = 总监深审——判不可达成 → 旧「停车终局」断言语义对齐。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", ""),
        }),
    );
    // re: 失败锚点（远端派发合法形态，拓扑硬闸不拦）→ 短路确定性 FAIL。
    let issue = issue_in_review(
        &deps.store,
        "worker 循环升级",
        "[CHECK] re:验收完成标志XYZ",
        "## 结论\n交付完成",
    );
    deps.store
        .insert_dispatch(
            "task-pr5-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-pr5-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    // worker 交付含行首循环标记。
    deps.store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "## 结论\n已尝试多轮仍失败\nREDISPATCH_LOOP: 并发窗口在本节点环境无法收敛\n已尝试方案：\n- 方案A：加锁 失败\n- 方案B：退避重试 失败"
                .to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("循环升级路径必须闭环不报错");
    assert!(reviewed);

    // 停车转人工：不发车、保持 in_review、🛑 评论带卡点原文。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "循环喊停尊重：不再自动重派"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "循环喊停停车保持 in_review"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let up = comments
        .iter()
        .find(|c| c.content.contains("🛑 worker 循环升级"))
        .expect("必须有循环喊停转人工评论");
    assert!(
        up.content.contains("无法收敛"),
        "卡点原文必须在: {}",
        up.content
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("escalate_human")
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    // 总监穷尽适配（批 3）：最新 auto_decide 行 = 本臂原语义（terminal_close
    // 的 escalate_human 行在前、原臂补记在后）——取最新行断言。
    let decide = audit
        .iter()
        .rev()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(details.contains("worker_loop_marker"), "{details}");
    assert!(
        nemesis_board::handoff::handoff_path(&ws, &issue.number).is_file(),
        "停车档案必须落盘"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ----------：最后通牒轮（环境不可达验收自动裁决 2026-12-04 批 B） ----------

/// 最后通牒轮（批 B，NB-50/53/59 恢复路径核心）：worker 声明无解且挑战
/// 出口从未有效使用（零痕迹——从未提交块、从未弹回、从未受理、通牒未发）
/// → 不直接停车，落通牒评论并改派最后一轮（评论 marker 前缀 = 轮次绑定
/// 注入载体，修正版 schema 随本次重派进任务文本）；二次声明才停车。
/// 锚点 FAIL 短路提供确定性 verdict，全程无 LLM。
#[tokio::test]
async fn worker_loop_declaration_unused_exit_gets_lastcall_round() {
    use nemesis_board::models::dispatch_state;

    let (deps, _ws) = review_deps("challenge-lastcall-fresh");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true, "max_redispatch": 9}}"#,
    )
    .unwrap();
    let issue = issue_in_review_no_delivery(&deps.store, "通牒单", "[CHECK] re:验收完成标志XYZ");
    deps.store
        .insert_dispatch(
            "task-lc-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-lc-1", dispatch_state::DONE)
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n已尝试多轮仍失败\nREDISPATCH_LOOP: 并发窗口在本节点环境无法收敛\n已尝试方案：\n- 方案A：加锁 失败",
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("通牒路径必须闭环不报错");
    assert!(reviewed);

    // 不停车：派发数 +1（通牒轮发车）；无 🛑 升级评论。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        2,
        "出口从未有效使用 → 通牒轮重派发车而非停车"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("🛑 worker 循环升级")),
        "出口从未使用不得直接停车"
    );
    let lc = comments
        .iter()
        .find(|c| c.content.contains(nemesis_board::CHALLENGE_LASTCALL_MARKER))
        .expect("必须有通牒评论");
    assert!(
        lc.content
            .starts_with(nemesis_board::CHALLENGE_NUDGE_MARKER),
        "通牒评论 = 重派任务文本注入载体（starts_with probe 兼容）：{}",
        lc.content
    );
    assert!(
        lc.content.contains("无法收敛"),
        "上次声明须带出：{}",
        lc.content
    );
    // 审计留痕 challenge_lastcall。
    let audit = deps.store.list_activity(issue.id).unwrap();
    assert!(
        audit.iter().any(|a| {
            a.action == "auto_decide"
                && a.details
                    .as_deref()
                    .unwrap_or("")
                    .contains("challenge_lastcall")
        }),
        "通牒必须有审计留痕"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// NB-50/53/59 形态（批 B）：worker 上一拍照官方模板提交过挑战块但被格式
/// 弹回（模板缺陷期出口形同虚设），本拍声明无解 → 不停车，最后一轮带修正
/// 版模板（通牒评论随重派波注入任务文本）。锚点 FAIL 短路全程无 LLM。
#[tokio::test]
async fn worker_loop_declaration_after_format_bounce_gets_lastcall_round() {
    use nemesis_board::models::dispatch_state;

    let (deps, _ws) = review_deps("challenge-lastcall-bounced");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true, "max_redispatch": 9}}"#,
    )
    .unwrap();
    let issue =
        issue_in_review_no_delivery(&deps.store, "弹回后通牒单", "[CHECK] re:验收完成标志XYZ");
    // 第 1 拍：worker 照旧模板提交（条目顶格 = 模板缺陷期真实产物，解析
    // 不到条目 → 格式弹回），FAIL 照常重派。
    deps.store
        .insert_dispatch(
            "task-lcb-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-lcb-1", dispatch_state::DONE)
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n受阻\n<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n- source: file:docs/prd.md\n  text_hash: -\n  evidence: 照模板抄写\nproposal: 放开缩放冻结\n</CHALLENGE>",
    );
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("首拍必须闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        2,
        "首拍格式弹回 + FAIL 应照常重派"
    );

    // 第 2 拍：worker 声明无解 → 出口曾用但全被格式弹回 → 最后通牒轮。
    for row in deps.store.list_dispatches(issue.id).unwrap() {
        let _ = deps
            .store
            .finish_dispatch(&row.task_id, dispatch_state::DONE);
    }
    deps.store
        .transition_issue(
            issue.id,
            nemesis_board::IssueStatus::InReview,
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n已尝试多轮仍失败\nREDISPATCH_LOOP: 缩放钉死无法满足验收",
    );
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("次拍必须闭环");
    assert!(reviewed);

    // 通牒轮发车而非停车。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        3,
        "格式弹回史 → 通牒轮重派发车而非停车"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("🛑 worker 循环升级")),
        "出口从未诚实可用不得直接停车"
    );
    let lc = comments
        .iter()
        .find(|c| c.content.contains(nemesis_board::CHALLENGE_LASTCALL_MARKER))
        .expect("必须有通牒评论");
    assert!(
        lc.content
            .starts_with(nemesis_board::CHALLENGE_NUDGE_MARKER),
        "{}",
        lc.content
    );
    assert!(
        lc.content.contains("缩放钉死"),
        "上次声明须带出：{}",
        lc.content
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    assert!(
        audit.iter().any(|a| {
            a.action == "auto_decide"
                && a.details
                    .as_deref()
                    .unwrap_or("")
                    .contains("challenge_lastcall")
        }),
        "通牒必须有审计留痕"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 通牒后二次声明（挑战已给过出口、知情坚持）→ 停车转人工（基线语义）。
/// 锚点 FAIL 短路全程无 LLM。
#[tokio::test]
async fn worker_loop_declaration_after_lastcall_parks() {
    use nemesis_board::IssueStatus;

    let (deps, ws) = review_deps("challenge-lastcall-then-park");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true, "max_redispatch": 9}}"#,
    )
    .unwrap();
    // 总监穷尽适配（停车出口接总监批3）：判不可达成 → 停车终局断言语义对齐。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", ""),
        }),
    );
    let issue =
        issue_in_review_no_delivery(&deps.store, "通牒后停车单", "[CHECK] re:验收完成标志XYZ");
    deps.store
        .insert_dispatch(
            "task-lcp-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-lcp-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    // 预置通牒史（批 4 决策审计派生：`challenge_lastcall` 活动行为准）：
    // 上一拍已发过通牒，本次声明 = 知情坚持。
    deps.store
        .add_activity(
            issue.id,
            &nemesis_board::Actor::agent("node-a"),
            "auto_decide",
            Some(r#"{"decision":"challenge_lastcall"}"#),
        )
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n已尝试多轮仍失败\nREDISPATCH_LOOP: 并发窗口在本节点环境无法收敛",
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("通牒后路径必须闭环不报错");
    assert!(reviewed);

    // 知情坚持 → 停车转人工：不发车、保持 in_review、🛑 评论在场。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "通牒已发过二次声明 → 不再自动重派"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "知情坚持停车保持 in_review"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("🛑 worker 循环升级")),
        "必须有循环喊停转人工评论"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("escalate_human")
    );
    assert!(
        nemesis_board::handoff::handoff_path(&ws, &issue.number).is_file(),
        "停车档案必须落盘"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// [`super::challenge_exit_never_usable`] 探针五态（批 B 资格判定）：
/// 通牒已发过 / 曾受理 → false（知情坚持）；从未提交块 → true；提交过但
/// 全被格式弹回 → true（模板缺陷期出口形同虚设，NB-50/53/59）；提交过且
/// 格式过关（被证据/时效门拒）→ false（模板诚实可用，拒因是实体门不是
/// 格式门）。批 4 起通牒/受理/格式弹回三类史全部落 `activity_log` 决策
/// 行（决策词常量），`<CHALLENGE>` 提交史仍读评论（worker 线格式合法）。
#[test]
fn challenge_exit_never_usable_probe_states() {
    use nemesis_board::{
        CHALLENGE_LASTCALL, CHALLENGE_REJECT_REASON_MALFORMED, CHALLENGE_REJECTED,
    };
    let dir = std::env::temp_dir().join(format!("nb-chal-exit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let mk_issue = |title: &str| {
        store
            .create_issue(nemesis_board::NewIssue {
                title: title.into(),
                creator: nemesis_board::Actor::agent("node-a"),
                ..Default::default()
            })
            .unwrap()
    };
    let add = |issue_id: i64, author: nemesis_board::Actor, content: &str| {
        store
            .add_comment(nemesis_board::NewComment {
                issue_id,
                author,
                content: content.into(),
                parent_id: None,
                ctype: nemesis_board::CommentType::Comment,
            })
            .unwrap();
    };
    // 决策行种子（批 4：通牒/受理/格式弹回史 = auto_decide 决策行）。
    let seed_decide = |issue_id: i64, decision: &str, reason: &str| {
        store
            .add_activity(
                issue_id,
                &nemesis_board::Actor::agent("node-a"),
                "auto_decide",
                Some(&serde_json::json!({ "decision": decision, "reason": reason }).to_string()),
            )
            .unwrap();
    };

    // 从未提交块 → true。
    let i1 = mk_issue("零痕迹单");
    assert!(
        super::challenge_exit_never_usable(&store, i1.id, "node-a").unwrap(),
        "从未尝试 = 出口从未有效使用"
    );

    // 提交过但全被格式弹回 → true（NB-50/53/59）。
    let i2 = mk_issue("格式弹回单");
    add(
        i2.id,
        nemesis_board::Actor::agent("node-b"),
        "<CHALLENGE>\ntype: requirement_conflict\n</CHALLENGE>",
    );
    seed_decide(i2.id, CHALLENGE_REJECTED, CHALLENGE_REJECT_REASON_MALFORMED);
    assert!(
        super::challenge_exit_never_usable(&store, i2.id, "node-a").unwrap(),
        "尝试过但全被格式弹回 = 出口从未诚实可用"
    );

    // 提交过且格式过关被证据门拒 → false（模板诚实可用）。
    let i3 = mk_issue("证据拒单");
    add(
        i3.id,
        nemesis_board::Actor::agent("node-b"),
        "<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:x.md\n    text_hash: -\n    evidence: \nproposal: p\n</CHALLENGE>",
    );
    seed_decide(i3.id, CHALLENGE_REJECTED, "证据缺失");
    assert!(
        !super::challenge_exit_never_usable(&store, i3.id, "node-a").unwrap(),
        "格式过关被证据拒 = 模板诚实可用，不得通牒"
    );

    // 通牒已发过 → false（知情坚持 → 停车）。
    let i4 = mk_issue("通牒已发单");
    seed_decide(i4.id, CHALLENGE_LASTCALL, "");
    assert!(
        !super::challenge_exit_never_usable(&store, i4.id, "node-a").unwrap(),
        "通牒已发过 = 出口已用尽"
    );

    // 曾受理 → false（修订链是正道）。
    let i5 = mk_issue("已受理单");
    add(
        i5.id,
        nemesis_board::Actor::agent("node-b"),
        "<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:x.md\n    text_hash: -\n    evidence: e\nproposal: p\n</CHALLENGE>",
    );
    seed_decide(i5.id, nemesis_board::CHALLENGE_ACCEPTED, "");
    assert!(
        !super::challenge_exit_never_usable(&store, i5.id, "node-a").unwrap(),
        "曾受理 = 修订链在走，不得通牒"
    );

    // 批 4 精化钉：格式弹回史 + 后来走通（受理在账）→ false。旧评论口径
    // 只认旧形态受理评论 + 扫格式弹回评论，会把这单误判「出口从未可用」
    // 再发通牒；新口径走通史压倒格式弹回史（decision 纯函数单一裁决）。
    let i6 = mk_issue("弹回后走通单");
    add(
        i6.id,
        nemesis_board::Actor::agent("node-b"),
        "<CHALLENGE>\ntype: requirement_conflict\n</CHALLENGE>",
    );
    seed_decide(i6.id, CHALLENGE_REJECTED, CHALLENGE_REJECT_REASON_MALFORMED);
    seed_decide(i6.id, nemesis_board::CHALLENGE_ACCEPTED, "");
    assert!(
        !super::challenge_exit_never_usable(&store, i6.id, "node-a").unwrap(),
        "格式弹回史 + 后来有效受理 = 出口已走通，不得再通牒"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ----------：需求级挑战块（挑战回路计划批 2） ----------

/// `detect_challenge_block` 语义钉死：只认 worker 侧（kind=agent 且
/// id≠评审方）评论里的 `<CHALLENGE>` 块；评审员/系统评论不触发（防自
/// 触发，同 [`detect_worker_loop_marker`] 哲学）；Valid/Malformed 都要
/// 透出（坏块显式拒，不许静默当无挑战）；轮次绑定同族。
#[test]
fn challenge_block_detection_semantics() {
    use nemesis_board::ChallengeIntake;
    let dir = std::env::temp_dir().join(format!("nb-challenge-detect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "挑战块语义单".into(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();

    // 无评论 → None。
    assert!(
        super::detect_challenge_block(&store, issue.id, "node-a", None)
            .unwrap()
            .is_none()
    );

    // 评审员/系统评论含块 → 不触发。
    for (author, ctype) in [
        (
            nemesis_board::Actor::agent("node-a"),
            nemesis_board::CommentType::Comment,
        ),
        (
            nemesis_board::Actor::system("board-review"),
            nemesis_board::CommentType::System,
        ),
    ] {
        store
            .add_comment(nemesis_board::NewComment {
                issue_id: issue.id,
                author,
                content: "<CHALLENGE>\ntype: requirement_conflict\n</CHALLENGE>".into(),
                parent_id: None,
                ctype,
            })
            .unwrap();
    }
    assert!(
        super::detect_challenge_block(&store, issue.id, "node-a", None)
            .unwrap()
            .is_none(),
        "评审员/系统评论不得触发"
    );

    // worker 合法块 → Some(Valid)，字段齐全。
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "## 结论\n仍失败\n<CHALLENGE>\ntype: capability_gap\nconstraints:\n  - source: file:x.md\n    text_hash: -\n    evidence: 缺 chrome\nproposal: 改纯计算方案\n</CHALLENGE>".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    match super::detect_challenge_block(&store, issue.id, "node-a", None).unwrap() {
        Some(ChallengeIntake::Valid(b)) => {
            assert_eq!(
                b.challenge_type,
                nemesis_board::ChallengeType::CapabilityGap
            );
            assert_eq!(b.proposal, "改纯计算方案");
        }
        other => panic!("worker 合法块必须透出 Valid，实际 {other:?}"),
    }

    // 坏块（有开无合）→ Some(Malformed)（不许静默当无挑战）。
    let issue2 = store
        .create_issue(nemesis_board::NewIssue {
            title: "坏块单".into(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue2.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "<CHALLENGE>\ntype: requirement_conflict\n".into(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    assert!(matches!(
        super::detect_challenge_block(&store, issue2.id, "node-a", None).unwrap(),
        Some(ChallengeIntake::Malformed(_))
    ));

    // 轮次绑定：cutoff=极晚 → 旧轮块不再生效。
    assert!(
        super::detect_challenge_block(&store, issue.id, "node-a", Some(i64::MAX))
            .unwrap()
            .is_none(),
        "最新派发之前的旧轮块已由重派答复"
    );

    // 关闭态声明提取：Valid → proposal + 关闭注记；Malformed → 占位。
    let decl = super::challenge_declaration_text(
        &super::detect_challenge_block(&store, issue.id, "node-a", None)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(decl.contains("挑战回路已关闭"), "{decl}");
    assert!(decl.contains("改纯计算方案"), "{decl}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 挑战受理停车全链：worker 交付带合法 `<CHALLENGE>`（requirement_conflict
/// + file: 引用 hash 与工作区现文一致 + 证据在场）→ intake 门 Accept →
/// 不重派直接停车（unlimited_mode 覆盖不了——单据需要修订而非重做）。
/// 锚点 FAIL 短路提供确定性 verdict，全程无 LLM。
#[tokio::test]
async fn challenge_block_accept_parks_for_amendment() {
    let (deps, _ws) = review_deps("challenge-accept");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true}}"#,
    )
    .unwrap();
    // 工作区被引用文件（时效门 hash 比对目标）。
    let prd = deps.workspace.join("docs");
    std::fs::create_dir_all(&prd).unwrap();
    std::fs::write(prd.join("prd.md"), "PRD v2：搜索框必须支持 UIA 自动化").unwrap();
    let hash = nemesis_board::text_hash_of(&std::fs::read(prd.join("prd.md")).unwrap());
    // re: 失败锚点 → 短路确定性 FAIL。（交付评论在派发后经
    // [`add_worker_delivery`] 落库——先派发后交付的真实时序，避免秒级
    // 时间戳跨秒裁掉交付导致挑战失检的时序假红。）
    let issue =
        issue_in_review_no_delivery(&deps.store, "挑战受理单", "[CHECK] re:验收完成标志XYZ");
    deps.store
        .insert_dispatch(
            "task-ch-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-ch-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        &format!(
            "## 结论\n交付受阻\n<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:docs/prd.md\n    text_hash: {hash}\n    evidence: 探针输出 InvokePattern=0\nproposal: 拆放开 UIA 冻结的前置子单\n</CHALLENGE>"
        ),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("挑战受理路径必须闭环不报错");
    assert!(reviewed);

    // 不发车：派发数不涨；源单挂起（Blocked——修订单评审通过后系统自动
    // 恢复重派，评审期间状态机级防发车/防父单联动垫升）。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "挑战受理后不得再重派（unlimited_mode 也覆盖不了）"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Blocked,
        "挑战受理挂起：源单 Blocked（批 3 挂起语义：评审期间状态机级防发车）"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let accepted = comments
        .iter()
        .find(|c| c.content.contains("挑战受理"))
        .expect("必须有挑战受理评论");
    assert!(
        accepted.content.contains("UIA 冻结的前置子单"),
        "{}",
        accepted.content
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("❌ agent 验收未通过")),
        "受理闸在重派意见之前生效"
    );
    // 审计留痕：decision=challenge_amendment_created（批 3：受理建修订单
    // 全链；停车降级形态才是 challenge_accepted）+ 类型/修订方向。
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(details.contains("challenge_amendment_created"), "{details}");
    assert!(details.contains("requirement_conflict"), "{details}");
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 坏块不吞：worker 交付带格式不合法的挑战块（有开无合）→ 拒因评论
///（带 schema 指引）+ fall through 既有 FAIL 处置（重派意见照常落）。
#[tokio::test]
async fn challenge_block_malformed_rejects_then_falls_through() {
    let (deps, _ws) = review_deps("challenge-malformed");
    let issue = issue_in_review_no_delivery(&deps.store, "坏块单", "[CHECK] re:验收完成标志XYZ");
    deps.store
        .insert_dispatch(
            "task-ch-2",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-ch-2", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n受阻\n<CHALLENGE>\ntype: requirement_conflict\n",
    );

    review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("坏块路径必须闭环不报错");

    let comments = deps.store.list_comments(issue.id).unwrap();
    let rej = comments
        .iter()
        .find(|c| c.content.contains("挑战块格式不合法"))
        .expect("必须有坏块拒因评论");
    assert!(rej.content.contains("</CHALLENGE>"), "{}", rej.content);
    assert!(
        rej.content.contains("requirement_conflict"),
        "拒因须带 schema 指引"
    );
    // 批 A：弹回评论以 marker 开头（= 下一拍重派的轮次绑定注入载体），
    // 且内嵌修正版 schema 可被解析器原样接受（咬合契约——worker 照弹回
    // 评论里的模板重抄必须格式过关）。
    assert!(
        rej.content
            .starts_with(nemesis_board::CHALLENGE_NUDGE_MARKER),
        "弹回评论须以 marker 开头：{}",
        rej.content
    );
    match nemesis_board::parse_challenge_block(&rej.content) {
        nemesis_board::ChallengeIntake::Valid(b) => {
            assert_eq!(b.constraints.len(), 2, "内嵌 schema 两条示例条目必须成条");
        }
        other => panic!("弹回评论内嵌 schema 必须可解析（咬合契约），实际 {other:?}"),
    }
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("❌ agent 验收未通过")),
        "拒后必须 fall through 既有重派处置"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// NB-30/NB-35 实录回归锁（挑战诱导边沿放宽 2026-12-03）：签名换形
/// （每轮失败锚点集不同）凑不满同签名 Continue(2)，旧诱导臂（同签名
/// 第 2 拍）被绕过 → worker 拿不到挑战叉，走旧 REDISPATCH_LOOP 停车，
/// 修订回路全程未触达。现语义：第 2 拍失败起（round>=1）无论签名形态
/// 都落诱导段；且每单至多一次（闩 = 评论流扫 marker，worker 无视重发
/// 只制造噪声）。锚点 FAIL 短路提供确定性 verdict，全程无 LLM。
#[tokio::test]
async fn challenge_nudge_fires_on_morphing_signature_second_fail_and_latches() {
    use nemesis_board::models::dispatch_state;

    let (deps, _ws) = review_deps("challenge-nudge-morph");
    // max_redispatch 拉高：round 2 评审不被保险丝停车 → 闩断言真实抵达
    // 诱导臂（同签名 Continue(2) 旧代码会在此重落一条）。
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"max_redispatch": 9}}"#,
    )
    .unwrap();
    // 两条 re: 锚——首拍双锚全挂、次拍仅挂 BETA：签名换形（Continue(1)
    // 两拍，旧边沿永远不触发）。
    let issue = issue_in_review_no_delivery(
        &deps.store,
        "换形签名诱导单",
        "[CHECK] re:ALPHA标记XYZ\n[CHECK] re:BETA标记XYZ",
    );
    deps.store
        .insert_dispatch(
            "task-nudge-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-nudge-1", dispatch_state::DONE)
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n交付完成（两个标记都未实现）",
    );

    let nudge_count = |deps: &BoardReviewDeps, issue_id: i64| -> usize {
        deps.store
            .list_comments(issue_id)
            .unwrap()
            .iter()
            .filter(|c| c.content.starts_with(nemesis_board::CHALLENGE_NUDGE_MARKER))
            .count()
    };
    // 真实流里 worker 完成任务时派发行落 done——测试须同样收尾，否则
    // has_active_dispatch 让位闸（闭环-13 并发预检）会把下一拍重派拦成
    // 「让位不发车」（在途行永远在途 = 测试环境假象）。
    let finish_active_dispatches = |deps: &BoardReviewDeps, issue_id: i64| {
        for row in deps.store.list_dispatches(issue_id).unwrap() {
            let _ = deps
                .store
                .finish_dispatch(&row.task_id, dispatch_state::DONE);
        }
    };

    // 第 1 拍（round 0）：FAIL 照常重派，无诱导段（< 第 2 拍）。
    // 注意交付文案不得出现标记名——re: 锚是对交付文本的正则，写了即命中。
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("首拍必须闭环");
    assert!(reviewed);
    assert_eq!(
        nudge_count(&deps, issue.id),
        0,
        "round 0 不得落诱导段（最早第 2 拍失败起）"
    );
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        2,
        "首拍 FAIL 应重派发车"
    );

    // 回 in_review + worker 收尾第 2 轮派发 + 第 2 轮交付（命中 ALPHA
    // 不命中 BETA → 签名换形）。
    finish_active_dispatches(&deps, issue.id);
    deps.store
        .transition_issue(
            issue.id,
            nemesis_board::IssueStatus::InReview,
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n交付完成，已实现第一个标记（另一个标记未做）",
    );

    // 第 2 拍（round 1，签名不同 → 仍 Continue(1)）：代际边沿必须落诱导段。
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("次拍必须闭环");
    assert!(reviewed);
    assert_eq!(
        nudge_count(&deps, issue.id),
        1,
        "第 2 拍失败（换形签名）必须落诱导段——旧同签名边在此永远不触发"
    );
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        3,
        "次拍 FAIL 应重派发车（诱导段随本次重派组装注入提示词）"
    );

    // 第 3 拍（round 2，同签名 Continue(2)，旧代码会再落一条）：闩生效不重落。
    finish_active_dispatches(&deps, issue.id);
    deps.store
        .transition_issue(
            issue.id,
            nemesis_board::IssueStatus::InReview,
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n再次交付，第一个标记已在（另一个标记仍未做）",
    );
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("三拍必须闭环");
    assert!(reviewed);
    assert_eq!(
        nudge_count(&deps, issue.id),
        1,
        "闩生效——诱导段每单至多一条（worker 无视重发只制造噪声）"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 入口关闭确认臂（挑战回路计划批 5 同源单链上限）：gate 生效且 intent 未变
/// → worker 交付里的 `<CHALLENGE>` 确认块只记账审计（第 1 次）+ 源单保持
/// Blocked 停车态——不重开链、不建修订单、不走 intake 时效门（刻意不建
/// workspace 引用文件以证明入口已关不经 hash 解析）。
#[tokio::test]
async fn challenge_gate_closed_logs_confirm_and_keeps_parked() {
    let (deps, _ws) = review_deps("challenge-gate-confirm");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true}}"#,
    )
    .unwrap();
    let issue =
        issue_in_review_no_delivery(&deps.store, "入口关闭确认单", "[CHECK] re:验收完成标志XYZ");
    deps.store
        .insert_dispatch(
            "task-gate-cf-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch(
            "task-gate-cf-1",
            nemesis_board::models::dispatch_state::DONE,
        )
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n障碍同前\n<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:docs/nonexistent.md\n    text_hash: 0000000000000000\n    evidence: 与既往矛盾一致确认\nproposal: 等待人工修订单据\n</CHALLENGE>",
    );

    // 以单据现态 + 最后派发目标关入口（模拟此前已有 2 条终结链关闭入口）。
    // gate 机器事实在 board.db `challenge_gate` 表（批4-4 评论去 IPC 化）。
    let cur = deps.store.get_issue(issue.id).unwrap();
    let intent = nemesis_board::intent_fingerprint_of_issue(&cur, Some("node-b"));
    let (_, just_closed) = deps
        .store
        .close_challenge_gate(issue.id, &intent, 2)
        .unwrap();
    assert!(just_closed);

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("关闭期确认臂必须闭环不报错");
    assert!(reviewed);

    // 不重派、不建修订单、保持 Blocked、gate 仍在。
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 1);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Blocked,
        "关闭期确认块必须让源单回 Blocked 停车态"
    );
    assert_eq!(
        deps.store.list_issues(&Default::default()).unwrap().len(),
        1,
        "关闭期不得新建修订单"
    );
    let gate_after = deps.store.challenge_gate_of(issue.id).unwrap();
    assert!(gate_after.is_some(), "intent 未变不得误清 gate");
    // 确认臂只记账：gate 行不被改写（锚与链数原样）。
    let gate_after = gate_after.unwrap();
    assert_eq!(gate_after.intent_hash, intent);
    assert_eq!(gate_after.chains, 2);

    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("⛔ 挑战确认（入口关闭期）第 1 次")
                && c.content.contains("chains=2")),
        "必须有第 1 次关闭期确认评论：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(details.contains("challenge_confirm_logged"), "{details}");
    assert!(details.contains("\"confirm_seq\":1"), "{details}");
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 入口自动重开（挑战回路计划批 5）：gate 锚定旧 intent 指纹，单据现态已变
/// → 自动 clear_gate 清账，本次挑战照常走受理建修订单全链。
#[tokio::test]
async fn challenge_gate_reopens_when_intent_changes() {
    let (deps, _ws) = review_deps("challenge-gate-reopen");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true}}"#,
    )
    .unwrap();
    let prd = deps.workspace.join("docs");
    std::fs::create_dir_all(&prd).unwrap();
    std::fs::write(prd.join("prd.md"), "PRD v3：更新后约束文本").unwrap();
    let hash = nemesis_board::text_hash_of(&std::fs::read(prd.join("prd.md")).unwrap());

    let issue =
        issue_in_review_no_delivery(&deps.store, "入口重开单", "[CHECK] re:验收完成标志XYZ");
    deps.store
        .insert_dispatch(
            "task-gate-ro-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch(
            "task-gate-ro-1",
            nemesis_board::models::dispatch_state::DONE,
        )
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        &format!(
            "## 结论\n受阻\n<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:docs/prd.md\n    text_hash: {hash}\n    evidence: 修订后探针仍报矛盾\nproposal: 放开新约束段\n</CHALLENGE>"
        ),
    );

    // 种一个与当前单据指纹不匹配的旧 gate（等价单据已被人工修订）。
    deps.store
        .close_challenge_gate(issue.id, "stale-intent-before-edit", 2)
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("intent 变化重开路径必须闭环不报错");
    assert!(reviewed);

    assert!(
        deps.store.challenge_gate_of(issue.id).unwrap().is_none(),
        "intent 变化必须清账重开 gate"
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(
        details.contains("challenge_amendment_created"),
        "重开后必须照常受理建修订单：{details}"
    );
    assert_eq!(
        deps.store.list_issues(&Default::default()).unwrap().len(),
        2,
        "重开后必须建出 1 张修订单"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 物种二闸（挑战回路计划批 5 终局三分流 a 臂）：既往链已证明修订可行
/// （repro_passed=true）且本挑战约束源与其重叠 → 挑战通道关闭、审计
/// challenge_species_two_gate、不建修订单，直接 fall through 执行轨道重派。
#[tokio::test]
async fn challenge_species_two_gate_closes_channel_and_falls_through() {
    let (deps, _ws) = review_deps("challenge-species-two");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true}}"#,
    )
    .unwrap();
    let prd = deps.workspace.join("docs");
    std::fs::create_dir_all(&prd).unwrap();
    std::fs::write(prd.join("prd.md"), "PRD v4：已验证可行的约束").unwrap();
    let hash = nemesis_board::text_hash_of(&std::fs::read(prd.join("prd.md")).unwrap());

    let issue =
        issue_in_review_no_delivery(&deps.store, "物种二检验单", "[CHECK] re:验收完成标志XYZ");
    deps.store
        .insert_dispatch(
            "task-sp2-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-sp2-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        &format!(
            "## 结论\n依然做不到\n<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:docs/prd.md\n    text_hash: {hash}\n    evidence: 本次执行失败退出码 1\nproposal: 继续放松 PRD v4\n</CHALLENGE>"
        ),
    );

    // 铺底一条已复现通过且约束源重合的既往链（未达单链上限、未关 gate）。
    let mut ledger = nemesis_board::ChallengeChainLedger::load(&deps.workspace);
    ledger.open_chain(issue.id, 999);
    assert!(ledger.set_chain_constraints(issue.id, vec!["file:docs/prd.md".to_string()]));
    assert!(ledger.mark_repro(issue.id, true));
    assert!(ledger.close_chain(issue.id, "settled"));

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("物种二闸必须闭环不报错");
    assert!(reviewed);

    assert_eq!(
        deps.store.list_issues(&Default::default()).unwrap().len(),
        1,
        "物种二闸不得建新修订单"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("同一约束重复挑战")),
        "必须有物种二拒因评论：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("❌ agent 验收未通过")),
        "物种二闸必须 fall through 执行轨道（既有重派处置）"
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    assert!(
        audit.iter().any(|a| a.action == "auto_decide"
            && a.details
                .as_deref()
                .unwrap_or("")
                .contains("challenge_species_two_gate")),
        "必须落 challenge_species_two_gate 审计"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 项目级链计数闸（挑战回路计划批 5 全局乒乓兜底）：项目下跨源单累计终结
/// 挑战链达 max_chains_per_project（设 2）→ 第三单的合法挑战不建修订单、
/// 不重派，停车转人工（单子保持验收中；项目级诊断包并入缺口评论）+
/// 审计 challenge_project_chain_gate。
#[tokio::test]
async fn challenge_project_chain_gate_stops_new_chain_at_limit() {
    use nemesis_board::{Actor, NewIssue};

    let (deps, _ws) = review_deps("challenge-project-gate");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true, "challenge": {"max_chains_per_project": 2}}}"#,
    )
    .unwrap();
    // 总监穷尽适配（停车出口接总监批3）：判不可达成 → 停车终局断言语义对齐。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", ""),
        }),
    );
    let prd = deps.workspace.join("docs");
    std::fs::create_dir_all(&prd).unwrap();
    std::fs::write(prd.join("prd.md"), "PRD 项目级约束").unwrap();
    let hash = nemesis_board::text_hash_of(&std::fs::read(prd.join("prd.md")).unwrap());

    let proj_dir = deps.home.join("proj-challenge");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let project = deps
        .store
        .create_project(
            "挑战项目",
            "desc",
            None,
            "📋",
            "AC",
            Some(proj_dir.to_string_lossy().as_ref()),
            None,
            "project-dev",
        )
        .unwrap();
    let reviewer = Actor::agent("node-a");

    // 2 张同项目历史单各自消费 1 条终结挑战链（验证跨源单按项目聚合）。
    let prev1 = deps
        .store
        .create_issue(NewIssue {
            title: "项目历史单1".into(),
            project_id: Some(project.id),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    let prev2 = deps
        .store
        .create_issue(NewIssue {
            title: "项目历史单2".into(),
            project_id: Some(project.id),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    {
        let mut ledger = nemesis_board::ChallengeChainLedger::load(&deps.workspace);
        ledger.open_chain(prev1.id, 901);
        ledger.set_chain_constraints(prev1.id, vec!["file:docs/a.md".into()]);
        ledger.close_chain(prev1.id, "settled");
        ledger.open_chain(prev2.id, 902);
        ledger.set_chain_constraints(prev2.id, vec!["file:docs/b.md".into()]);
        ledger.close_chain(prev2.id, "failed");
    }

    // 第 3 张同项目单发起合法挑战（本单自己 0 条历史链，单单闸不命，专测项目闸）。
    let issue = deps
        .store
        .create_issue(NewIssue {
            title: "项目超限检验单".into(),
            project_id: Some(project.id),
            acceptance_criteria: Some("[CHECK] re:验收完成标志XYZ".into()),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    // 先派发后交付（真实时序）：detect_challenge_block 只认最新派发之后
    // 写入的评论，秒级时间戳在并行套件负载下会跨秒——交付写在派发前会
    // 随机被时效闸裁掉（挑战失检 → fall through 重派假红，全量套件实证）。
    deps.store
        .insert_dispatch("task-pg-1", issue.id, "node-b", &reviewer)
        .unwrap();
    deps.store
        .finish_dispatch("task-pg-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    add_worker_delivery(
        &deps.store,
        issue.id,
        &format!(
            "## 结论\n受阻\n<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:docs/prd.md\n    text_hash: {hash}\n    evidence: 探针报错冲突\nproposal: 放开项目约束\n</CHALLENGE>"
        ),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("项目链数闸必须闭环不报错");
    assert!(reviewed);

    // 不建修订单、不重派（项目下 3 张单仍是 3 张）、停车转人工（单子
    // 保持验收中；项目级诊断包并入缺口评论）+ 审计。
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 1);
    assert_eq!(
        deps.store.list_issues(&Default::default()).unwrap().len(),
        3,
        "项目链数超限不得建新修订单"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "项目链数超限 = 停车转人工（单子保持验收中，不自动取消）"
    );
    assert!(
        nemesis_board::handoff::handoff_path(&_ws, &issue.number).is_file(),
        "停车档案必须落盘"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let gate_comment = comments
        .iter()
        .find(|c| c.content.contains("项目级挑战链数超限"))
        .expect("必须有项目级挑战链数超限停车评论");
    assert!(
        gate_comment.content.contains("项目级诊断包"),
        "须带诊断包段：{}",
        gate_comment.content
    );
    assert!(
        gate_comment.content.contains("file:docs/a.md")
            && gate_comment.content.contains("file:docs/b.md"),
        "诊断包须列项目既有终结链约束源：{}",
        gate_comment.content
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    // 总监穷尽适配（批 3）：最新 auto_decide 行 = 本臂原语义（取最新行断言）。
    let decide = audit
        .iter()
        .rev()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide（challenge_project_chain_gate 决策）审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(
        details.contains("challenge_project_chain_gate"),
        "{details}"
    );
    assert!(
        details.contains("\"project_terminal_chains\":2"),
        "{details}"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 会话 token 预算（集群无人值守硬化）：⛔ 失败评论带
/// `fail_class: token_budget` 标记行 → Redispatch 决策链不重派直接转人工
/// （unlimited_mode 覆盖不了——预算耗尽是资源闸不是行为异常：重派会被
/// worker 入口拒接原样退回，换节点也不解，只有人工裁决能解）。锚点 FAIL
/// 短路提供确定性 verdict，全程无 LLM。
#[tokio::test]
async fn token_budget_fail_class_stops_redispatch_even_unlimited() {
    use nemesis_board::{CommentType, IssueStatus, NewComment};

    let (deps, _ws) = review_deps("p8-token-budget");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board": {"unlimited_mode": true}}"#,
    )
    .unwrap();
    // re: 失败锚点（远端派发合法形态，拓扑硬闸不拦）→ 短路确定性 FAIL。
    let issue = issue_in_review(
        &deps.store,
        "token 预算耗尽",
        "[CHECK] re:验收完成标志XYZ",
        "## 结论\n预算耗尽",
    );
    deps.store
        .insert_dispatch(
            "task-p8-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-p8-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    // worker ⛔ 失败评论（write_back 契约形态：失败正文 + 尾部
    // fail_class: <class> 标记行——classify_terminal_failure 识别文案
    // 以 💰 marker 开头后的标记行落库）。
    deps.store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "⛔ 任务失败\n💰 会话 token 预算耗尽（1500/1000）：本会话累计 token 用量已达预算上限，已停止处理。\nfail_class: token_budget"
                .to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("token 预算路径必须闭环不报错");
    assert!(reviewed);

    // 不发车：派发数不涨；状态保持 in_review（转人工）。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "token 预算耗尽后不得再重派（unlimited_mode 也覆盖不了）"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview
    );
    // 转人工评论含 💰 marker 与处置指引；不得再落 ❌ 重派意见。（定位用
    // config 键名——worker 失败评论正文也含「会话 token 预算耗尽」字样，
    // 直接 find marker 会误命中 worker 评论。）
    let comments = deps.store.list_comments(issue.id).unwrap();
    let esc = comments
        .iter()
        .find(|c| c.content.contains("agents.defaults.session_token_budget"))
        .expect("必须有 token 预算转人工评论");
    assert!(
        esc.content.contains("会话 token 预算耗尽"),
        "{}",
        esc.content
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("❌ agent 验收未通过")),
        "token 预算闸在重派意见之前生效"
    );
    // 审计留痕：decision=escalate_human + reason=token_budget。
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(details.contains("escalate_human"), "{details}");
    assert!(details.contains("token_budget"), "{details}");
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------------------------------------------------------------------------
// 看板项目档案：收口总结纯函数（facts/tree/root 守门）
// ---------------------------------------------------------------------------

#[test]
fn test_project_archive_root_guards_none_missing_and_existing() {
    // None（存量项目未绑定）/ 不存在路径 / 存在目录三态。
    assert!(super::project_archive_root(None).is_err());
    assert!(super::project_archive_root(Some("Z:/definitely/not/here-nb")).is_err());
    let dir = std::env::temp_dir().join(format!("nb-summary-root-{}-guard", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(super::project_archive_root(Some(dir.to_str().unwrap())).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_build_summary_facts_lists_issues_last_comment_and_decisions() {
    let dir = std::env::temp_dir().join(format!("nb-summary-facts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    let project = store
        .create_project(
            "总结项目",
            "描述X",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父单A".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let _child = store
        .create_issue(nemesis_board::NewIssue {
            title: "子单B".into(),
            project_id: Some(project.id),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: parent.id,
            author: nemesis_board::Actor::agent("node-x"),
            content: "✅ worker 汇报完成：交付 FINAL-EXCERPT".into(),
            parent_id: None,
            ctype: nemesis_board::models::CommentType::Comment,
        })
        .unwrap();
    store
        .add_activity(
            parent.id,
            &nemesis_board::Actor::system("t"),
            "auto_decide",
            Some(&serde_json::json!({"decision": "conflict_auto_resolve"}).to_string()),
        )
        .unwrap();

    let issues = store
        .list_issues(&nemesis_board::models::IssueFilter {
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let decisions = store
        .list_recent_activity(100, Some("auto_decide"))
        .unwrap();
    let facts = super::build_summary_facts(&store, &project, &issues, &decisions);

    assert!(facts.contains("总结项目"), "项目名应在清单: {facts}");
    assert!(
        facts.contains("父单A") && facts.contains("子单B"),
        "逐单应在清单: {facts}"
    );
    assert!(facts.contains("FINAL-EXCERPT"), "末评摘录应在清单: {facts}");
    assert!(
        facts.contains("conflict_auto_resolve"),
        "决策流应在清单: {facts}"
    );

    // 决策流按项目过滤：他单 auto_decide 不得混入。
    let other = store
        .create_issue(nemesis_board::NewIssue {
            title: "外部单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .add_activity(
            other.id,
            &nemesis_board::Actor::system("t"),
            "auto_decide",
            Some(&serde_json::json!({"decision": "redispatch"}).to_string()),
        )
        .unwrap();
    let decisions = store
        .list_recent_activity(100, Some("auto_decide"))
        .unwrap();
    let facts = super::build_summary_facts(&store, &project, &issues, &decisions);
    assert!(
        !facts.contains("redispatch"),
        "他单决策不得混入本项目清单: {facts}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_render_archive_tree_lists_dirs_hides_dotfiles() {
    let dir = std::env::temp_dir().join(format!("nb-summary-tree-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::create_dir_all(dir.join("records/NB-1/execution")).unwrap();
    std::fs::write(dir.join("docs/summary.md"), "x").unwrap();
    std::fs::write(dir.join("project.json"), "{}").unwrap();
    std::fs::write(dir.join(".gitignore"), "y").unwrap();

    let tree = super::render_archive_tree(&dir, 2);
    assert!(tree.contains("docs/"), "目录应带斜杠: {tree}");
    assert!(tree.contains("summary.md"), "文件应列出: {tree}");
    // depth=2 语义：records/ 的子目录可见，孙子（execution）以 …
    // 语义截断——附录只概览两层。
    assert!(tree.contains("NB-1/"), "二层目录应列出: {tree}");
    assert!(!tree.contains("execution/"), "三层目录应截断: {tree}");
    assert!(
        !tree.contains(".gitignore"),
        "点文件不应出现在结构树: {tree}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- 收口总结：失败不阻塞收口（goal 判据单测）----------
//
// run_project_summary 的前置检查在任何 LLM 调用之前失败（本测：主 agent
// 未就绪——moderator_loop 空槽）→ 返回 Err；summarize_fail_note 落
// timeline「summary」失败事件 + 顶层父单 System 评论；项目状态不动
// （completed 保持——失败不回滚收口状态机）。

#[tokio::test]
async fn summary_generation_failure_leaves_trace_and_keeps_completed() {
    use nemesis_board::archive::ensure_scaffold;
    use nemesis_board::models::IssueFilter;
    use nemesis_board::{Actor, NewIssue, ProjectPatch};

    let dir = std::env::temp_dir().join(format!("nb-summary-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    store.ensure_default_channels().unwrap();

    let archive_dir = dir.join("archive");
    std::fs::create_dir_all(&archive_dir).unwrap();
    ensure_scaffold(&archive_dir, 1, "收口总结失败测", "active").unwrap();

    let project = store
        .create_project(
            "收口总结失败测",
            "F9 失败留痕夹具",
            None,
            "",
            "",
            Some(archive_dir.to_str().unwrap()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    // active → in_progress → completed（状态机两步；run_project_summary
    // 要求 completed 才继续）。
    store
        .update_project(
            project.id,
            &ProjectPatch {
                status: Some("in_progress".into()),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .update_project(
            project.id,
            &ProjectPatch {
                status: Some("completed".into()),
                ..Default::default()
            },
        )
        .unwrap();

    let parent = store
        .create_issue(NewIssue {
            title: "父单".to_string(),
            description: String::new(),
            priority: 2,
            project_id: Some(project.id),
            creator: Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();

    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(
        nemesis_cluster::types::ClusterConfig {
            node_id: "node-a".to_string(),
            bind_address: "127.0.0.1:0".to_string(),
            peers: vec![],
            node_name: String::new(),
        },
    ));
    let deps = BoardReviewDeps {
        store: store.clone(),
        workspace: dir.clone(),
        home: dir.clone(),
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)), // 空槽 = 主 agent 未就绪
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };

    let err = super::run_project_summary(&deps, project.id)
        .await
        .expect_err("主 agent 未就绪必须 Err");
    assert!(
        err.contains("主 agent"),
        "失败原因应指明主 agent 未就绪: {err}"
    );

    super::summarize_fail_note(&deps, project.id, &err);

    // 顶层父单收到失败评论（诚实留痕）。
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("AI 收口总结生成失败") && c.content.contains(err.as_str())),
        "父单应有失败评论: {comments:?}"
    );
    // 档案 timeline 落 summary 失败事件。
    let timeline = std::fs::read_to_string(archive_dir.join("timeline.jsonl")).unwrap_or_default();
    assert!(
        timeline.contains("收口总结生成失败"),
        "timeline 应有失败事件: {timeline}"
    );
    // 收口状态机不被失败回滚：项目保持 completed。
    assert_eq!(store.get_project(project.id).unwrap().status, "completed");
    // 项目单清单可正常拉取（失败路径没有弄脏过滤器语义）。
    let _ = store
        .list_issues(&IssueFilter {
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- 启动重放守卫（BUG-2：评审链非重启韧性） ----------

/// 重放守卫夹具：建一张临时 store + 一个走到 in_review 的单据，
/// 返回 (store, issue_id, actor)。
fn replay_guard_fixture(name: &str) -> (Arc<nemesis_board::BoardStore>, i64, nemesis_board::Actor) {
    use nemesis_board::{Actor, IssueStatus, NewIssue};
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-review-replay-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    let actor = Actor::agent("node-a");
    let issue = store
        .create_issue(NewIssue {
            title: format!("重放守卫 {name}"),
            description: String::new(),
            priority: 2,
            creator: actor.clone(),
            ..Default::default()
        })
        .expect("create issue");
    // backlog → in_progress → in_review（合法链）。
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &actor)
        .expect("to in_progress");
    store
        .transition_issue(issue.id, IssueStatus::InReview, &actor)
        .expect("to in_review");
    (store, issue.id, actor)
}

#[test]
fn replay_guard_never_reviewed_replays() {
    // in_review 但从未评审（崩溃杀掉 spawn 的典型窗口）→ 重放。
    let (store, id, _actor) = replay_guard_fixture("never-reviewed");
    assert!(!super::review_already_concluded(&store, id));
}

#[test]
fn replay_guard_decided_sticks() {
    // 转移后评审已定案（含转人工）→ sticky，不重放（重放不得翻盘）。
    let (store, id, actor) = replay_guard_fixture("decided");
    store
        .add_activity(
            id,
            &actor,
            "auto_decide",
            Some(r#"{"decision":"auto_accept"}"#),
        )
        .unwrap();
    assert!(super::review_already_concluded(&store, id));
}

#[test]
fn replay_guard_stale_decide_replays() {
    // 旧轮结论（重派回 in_progress 再交付进 in_review）→ 本轮评审还没跑 → 重放。
    let (store, id, actor) = replay_guard_fixture("stale-decide");
    store
        .add_activity(
            id,
            &actor,
            "auto_decide",
            Some(r#"{"decision":"redispatch"}"#),
        )
        .unwrap();
    store
        .transition_issue(id, nemesis_board::IssueStatus::InProgress, &actor)
        .unwrap();
    store
        .transition_issue(id, nemesis_board::IssueStatus::InReview, &actor)
        .unwrap();
    assert!(!super::review_already_concluded(&store, id));
}

#[test]
fn replay_guard_rollback_window_sticks() {
    // audit.rollback 的人工纠错窗口：rollback 落的 status_changed 活动
    // details 是 audit_rollback 文本（非 JSON），不计为正常 in_review 转移
    // → in_review 归属上一次已定案的转移 → 不重放（重放会立刻翻盘毁掉窗口）。
    let (store, id, actor) = replay_guard_fixture("rollback");
    store
        .add_activity(
            id,
            &actor,
            "auto_decide",
            Some(r#"{"decision":"auto_accept"}"#),
        )
        .unwrap();
    store
        .add_activity(
            id,
            &actor,
            "status_changed",
            Some("audit_rollback:done→in_review:activity_id=1"),
        )
        .unwrap();
    assert!(super::review_already_concluded(&store, id));
}

#[test]
fn replay_guard_decide_without_transition_sticks() {
    // 有结论但查不到正常进入转移（旧数据）→ 保守不重放。
    let (store, id, actor) = replay_guard_fixture("no-enter");
    // 直接插一条 auto_decide，但把它前面唯一的正常转移换成非 in_review 目标
    // 是造不出「无进入转移」的——改用 rollback 形态把唯一转移标记为非正常。
    store
        .add_activity(
            id,
            &actor,
            "status_changed",
            Some("audit_rollback:done→in_review:activity_id=1"),
        )
        .unwrap();
    store
        .add_activity(
            id,
            &actor,
            "auto_decide",
            Some(r#"{"decision":"auto_accept"}"#),
        )
        .unwrap();
    assert!(super::review_already_concluded(&store, id));
}

#[test]
fn replay_guard_project_conclusion_probe() {
    // 项目级结论探测：任一顶层父单携带本项目的 auto_decide → 已结论。
    use nemesis_board::{Actor, NewIssue};
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-review-replay-proj-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    let actor = Actor::agent("node-a");
    // 引用完整性闸（系统性检查）后 create_issue 校验 project 存在——
    // fixture 必须先建真实项目再用其 id。
    let proj7 = store
        .create_project(
            "重放项目7",
            "",
            None,
            "📌",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let proj9 = store
        .create_project(
            "重放项目9",
            "",
            None,
            "📌",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let mk = |title: &str, pid: i64| -> i64 {
        store
            .create_issue(NewIssue {
                title: title.to_string(),
                description: String::new(),
                priority: 2,
                creator: actor.clone(),
                project_id: Some(pid),
                ..Default::default()
            })
            .unwrap()
            .id
    };
    let p1 = mk("父单1", proj7);
    let p2 = mk("父单2", proj7);
    // 无项目级结论 → 重放。
    assert!(!super::project_review_already_concluded(
        &store,
        &[p1, p2],
        proj7
    ));
    // 父单2 带项目 7 的收口结论（escalate sticky 同样算）→ 不重放。
    store
        .add_activity(
            p2,
            &actor,
            "auto_decide",
            Some(
                format!(r#"{{"decision":"project_escalate_human","verdict":"fail","project_id":{proj7}}}"#)
                    .as_str(),
            ),
        )
        .unwrap();
    assert!(super::project_review_already_concluded(
        &store,
        &[p1, p2],
        proj7
    ));
    // 结论挂在其他项目名下（项目9）→ 项目 7 仍视为未结论。
    let p3 = mk("父单3", proj9);
    store
        .add_activity(
            p3,
            &actor,
            "auto_decide",
            Some(
                format!(
                    r#"{{"decision":"project_complete","verdict":"pass","project_id":{proj9}}}"#
                )
                .as_str(),
            ),
        )
        .unwrap();
    assert!(!super::project_review_already_concluded(
        &store,
        &[p1],
        proj7
    ));
}

// ---------- render_project_artifacts_evidence（F）----------
// 父单收口评审输入此前只有 worker Delivery 声明摘要—— 真机实证评审员
// 因「产物内容未随报提供」对齐全在案的产物判 UNSURE 转人工。证据段把
// 项目目录真实清单+内容节选交给评审员，声明 vs 实物可对照。

#[test]
fn artifacts_evidence_lists_files_with_content_and_excludes_pipeline_dirs() {
    let root = std::env::temp_dir().join(format!("u3f6-a-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("tests")).unwrap();
    std::fs::create_dir_all(root.join("records/NB-10/execution")).unwrap();
    std::fs::create_dir_all(root.join("__pycache__")).unwrap();
    std::fs::write(root.join("report.md"), "# 测试报告\n20 passed").unwrap();
    std::fs::write(
        root.join("tests/test_calc.py"),
        "def test_add():\n    assert 1+1==2",
    )
    .unwrap();
    std::fs::write(root.join("calculator.py"), "def add(a,b):\n    return a+b").unwrap();
    std::fs::write(root.join(".baseline.json"), "{}").unwrap();
    std::fs::write(root.join("records/x.txt"), "should be excluded").unwrap();
    std::fs::write(root.join("__pycache__/c.pyc"), b"\x00\x01").unwrap();

    let out = super::render_project_artifacts_evidence(&root);
    assert!(out.contains("项目目录实物证据"), "标题在场");
    assert!(out.contains("report.md"), "根文件在清单: {out}");
    assert!(out.contains("tests/test_calc.py"), "子目录文件用相对路径");
    assert!(out.contains("20 passed"), "小文本附内容节选");
    assert!(!out.contains("records/x.txt"), "records/ 管线目录排除");
    assert!(!out.contains(".baseline.json"), "基线戳排除");
    assert!(!out.contains("__pycache__/c.pyc"), "__pycache__ 排除");
    let _ = std::fs::remove_dir_all(&root);
}

/// SAN-09：排除谓词与 transfer walk 同源（.venv 等依赖/缓存目录不挤占
/// 评审 prompt 上限）+ symlink 不跟随（外部树不得拉进评审 prompt）。
#[test]
fn artifacts_evidence_excludes_noise_dirs_and_never_follows_symlinks() {
    let root = std::env::temp_dir().join(format!("san9-a-{}", std::process::id()));
    let outside = std::env::temp_dir().join(format!("san9-out-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(root.join(".venv/lib")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("delivery.md"), "# 交付").unwrap();
    std::fs::write(root.join("src/main.py"), "print('hi')").unwrap();
    std::fs::write(root.join(".venv/lib/pkg.py"), "noise").unwrap();
    std::fs::write(outside.join("secret.txt"), "top secret").unwrap();

    let out = super::render_project_artifacts_evidence(&root);
    assert!(out.contains("delivery.md"), "真实交付在清单: {out}");
    assert!(out.contains("src/main.py"), "普通子目录照常列举");
    assert!(
        !out.contains(".venv"),
        "transfer walk 同源排除 .venv: {out}"
    );
    assert!(!out.contains("pkg.py"), ".venv 内容不进 prompt");

    // symlink → 外部树（Windows 无特权可能建不出来；建不出即跳过该臂）。
    #[cfg(unix)]
    let link_ok = std::os::unix::fs::symlink(&outside, root.join("external")).is_ok();
    #[cfg(windows)]
    let link_ok = std::os::windows::fs::symlink_dir(&outside, root.join("external")).is_ok();
    if link_ok {
        let out = super::render_project_artifacts_evidence(&root);
        assert!(
            !out.contains("secret.txt"),
            "symlink 不跟随：外部树不得进评审 prompt: {out}"
        );
        assert!(!out.contains("external"), "symlink 条目本身也不列举: {out}");
    }
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn artifacts_evidence_empty_dir_and_unreadable_dir_are_honest() {
    // 空目录 → 诚实注记「无任何交付产物」。
    let empty = std::env::temp_dir().join(format!("u3f6-b-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&empty);
    std::fs::create_dir_all(&empty).unwrap();
    let out = super::render_project_artifacts_evidence(&empty);
    assert!(out.contains("项目目录为空"), "{out}");
    let _ = std::fs::remove_dir_all(&empty);

    // 目录不可读（用文件路径冒充目录）→ 诚实注记不 panic。
    let not_dir = std::env::temp_dir().join(format!("u3f6-c-{}", std::process::id()));
    std::fs::write(&not_dir, "i am a file").unwrap();
    let out = super::render_project_artifacts_evidence(&not_dir);
    assert!(out.contains("项目目录不可读"), "{out}");
    let _ = std::fs::remove_file(&not_dir);
}

#[test]
fn artifacts_evidence_skips_large_and_binary_files_from_content_but_lists_them() {
    let root = std::env::temp_dir().join(format!("u3f6-d-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // 大文本（> 64KB 节选上限）：列清单不附内容。上限 8KB→64KB
    // （项目收口误升级根修：白盒验收报告 12.9KB 被旧上限整文件排除）。
    let big = "x".repeat(70 * 1024);
    std::fs::write(root.join("big.txt"), &big).unwrap();
    // 二进制扩展名：列清单不附内容。
    std::fs::write(root.join("model.bin"), b"\x00\x01\x02").unwrap();

    let out = super::render_project_artifacts_evidence(&root);
    assert!(
        out.contains("big.txt") && out.contains("71680 字节"),
        "{out}"
    );
    assert!(!out.contains("xxxxx"), "大文件不附内容节选");
    assert!(out.contains("model.bin"), "二进制也在清单");
    assert!(out.contains("未附内容节选"), "诚实披露哪些文件没有节选");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn artifacts_evidence_excerpts_follow_mtime_desc_final_evidence_first() {
    // 项目收口误升级根修：旧实现按路径字母序消耗节选
    // 预算，外围产物（design/*、evidence/*.json）吃光 12 文件预算，最终
    // 验收报告从未进入评审视野。节选必须按修改时间倒序——收口期最后触碰
    // 的文件（最终证据）排最前；「early.md」路径序在前但 mtime 更早。
    let root = std::env::temp_dir().join(format!("u3f6-e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("design")).unwrap();
    std::fs::write(root.join("design/ui-spec.md"), "design doc body").unwrap();
    std::fs::write(root.join("early.md"), "EARLY_MARKER 旧产物").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(80));
    std::fs::write(root.join("zz-final-report.md"), "FINAL_MARKER 最终验收报告").unwrap();

    let out = super::render_project_artifacts_evidence(&root);
    assert!(
        out.contains("FINAL_MARKER"),
        "最终证据必须有内容节选: {out}"
    );
    assert!(out.contains("EARLY_MARKER"), "预算充足时旧产物也有节选");
    let final_pos = out
        .find("【zz-final-report.md】")
        .expect("final excerpt header");
    let early_pos = out.find("【early.md】").expect("early excerpt header");
    assert!(
        final_pos < early_pos,
        "节选按 mtime 倒序：最终证据在前（final@{final_pos} < early@{early_pos}）"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn artifacts_evidence_walk_not_amputated_by_listing_cap() {
    // 项目收口四轮误升级根修：旧实现用清单上限 200
    // 早停 walk——清单展示与节选候选池共用同一截断，路径序靠后的文件既
    // 不进清单也不进节选池，评审员据「报告引用的测试源文件不在清单」误判
    // 交付不一致（清单停在 test/ 第 3 个文件，integration/regression/
    // sim/ui/world 测试全缺席）。修后：候选池吃满全树，清单截断只是展示
    // 预算且注记显式否定「不在清单=不存在」。
    let root = std::env::temp_dir().join(format!("u3f6-walk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // 造 250 个路径序靠前的旧文件（filler-000..249），把「新文件」挤到
    // 清单展示位之后。
    for i in 0..250 {
        std::fs::write(root.join(format!("filler-{i:03}.md")), "filler").unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(80));
    std::fs::write(root.join("zz-late-test-file.test.js"), "LATE_TEST_MARKER").unwrap();

    let out = super::render_project_artifacts_evidence(&root);
    // 节选候选池不受清单展示上限影响：路径序最末、mtime 最新的文件必须有节选。
    // 现场截断走 floor_char_boundary（BUG-20261127-042）：out 含中文标题，
    // 裸 `&out[..out.len().min(400)]` 断言失败时在多字节字符中间 panic 吞现场。
    assert!(
        out.contains("LATE_TEST_MARKER"),
        "路径序靠后的最新文件必须进节选池: {}",
        &out[..nemesis_types::utils::floor_char_boundary(&out, 400)]
    );
    // 全树 251 个文件：清单展示上限内不截断（400 > 251），总数如实。
    assert!(
        out.contains("共 251 个文件："),
        "{out_first}",
        out_first = &out[..nemesis_types::utils::floor_char_boundary(&out, 400)]
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// 2026-12-01 NB-6 父单收口三轮 FAIL 根修：工作区实物证据段——本地档
/// 交付（docs/scripts）全列 + bot 自有运行面目录按 nemesis-path 忽略表
/// 排除（logs/uploads/board/config/memory 不冒充评审视野，固有运行产物
/// 与交付证据不混淆）。
#[test]
fn workspace_artifacts_evidence_lists_delivery_and_excludes_bot_owned_dirs() {
    let root = std::env::temp_dir().join(format!("nb6-ws-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for d in [
        "docs",
        "scripts",
        "logs/board",
        "uploads",
        "board",
        "config",
        "memory",
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("docs/prd.md"), "# PRD\nAC-01 可加法").unwrap();
    std::fs::write(
        root.join("docs/testability-review.md"),
        "## 6.4 追溯矩阵\nTRACEABILITY_CHECK=PASS",
    )
    .unwrap();
    std::fs::write(
        root.join("scripts/check.py"),
        "print('TRACEABILITY_CHECK=PASS')",
    )
    .unwrap();
    std::fs::write(root.join("logs/board/x.jsonl"), "{}").unwrap();
    std::fs::write(root.join("uploads/img.png"), b"\x89PNG").unwrap();
    std::fs::write(root.join("board/board.db"), b"sqlite").unwrap();
    std::fs::write(root.join("config/config.json"), "{}").unwrap();
    std::fs::write(root.join("memory/MEMORY.md"), "bot memory").unwrap();

    let out = super::render_workspace_artifacts_evidence(&root);
    assert!(out.contains("主工作区实物证据"), "段标题在场: {out}");
    assert!(out.contains("docs/prd.md"), "交付清单: {out}");
    assert!(out.contains("docs/testability-review.md"), "报告清单在场");
    assert!(out.contains("scripts/check.py"), "脚本清单在场");
    assert!(out.contains("TRACEABILITY_CHECK=PASS"), "小文本附内容节选");
    assert!(!out.contains("logs/board"), "logs/ 排除");
    assert!(!out.contains("uploads/img.png"), "uploads/ 排除");
    assert!(!out.contains("board.db"), "board/ + db 扩展名排除");
    assert!(!out.contains("config/config.json"), "config/ 排除");
    assert!(!out.contains("memory/MEMORY.md"), "memory/ 排除");
    let _ = std::fs::remove_dir_all(&root);
}

/// 双根门控：本地执行档（Local）追加工作区段（根不存在也诚实注记不炸）；
/// 集群档（Cluster）no-op——交付经档案管线合并进项目目录，master 工作区
/// 固有文件不外泄进评审视野。
#[test]
fn workspace_evidence_appends_only_for_local_tier() {
    let mut summary = String::from("BASE");
    let missing = std::env::temp_dir().join(format!("nb6-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&missing);
    super::push_workspace_evidence_if_local(
        &mut summary,
        nemesis_board::ExecutionTier::Local,
        &missing,
    );
    assert!(
        summary.contains("BASE")
            && summary.contains("主工作区实物证据")
            && summary.contains("不可读"),
        "Local 臂追加段且根缺失诚实注记: {summary}"
    );

    let mut summary = String::from("BASE");
    super::push_workspace_evidence_if_local(
        &mut summary,
        nemesis_board::ExecutionTier::Cluster,
        &missing,
    );
    assert_eq!(summary, "BASE", "Cluster 臂 no-op");
}

// ---------- render_discipline_evidence（件4 组件5，纪律闭环评审注入）----------
// 变更集携带 `.discipline/` 时注入声明+证伪证据（抗糊弄二道闸：闸门保证
// 存在性/证伪真跑过，声明质量交评审员对照判断）；非纪律任务诚实跳过。
// 数据源 = 合并 commit 内 blob 原文（F- 同源，非执行者自述）。

#[test]
fn discipline_evidence_renders_declaration_and_falsification_from_commit() {
    let root = std::env::temp_dir().join(format!("disc-ev-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".discipline")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join(".discipline/declaration.json"),
        serde_json::json!({
            "root_cause": "src/parser.rs:42 未判空",
            "truth_source": "issue #12 复现栈",
            "invariant": "既有签名不破坏",
            "impact": "仅 parser 模块",
            "single_variable": "只改 parse_expr 判空分支",
            "falsification_cmd": "cargo test parse_expr",
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        root.join(".discipline/falsification-1.json"),
        serde_json::json!({
            "run": 1, "session": "sk-1",
            "command": "cargo test parse_expr", "passed": false,
            "output_excerpt": "test parse_expr ... FAILED",
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        root.join(".discipline/falsification-2.json"),
        serde_json::json!({
            "run": 2, "session": "sk-1",
            "command": "cargo test parse_expr", "passed": true,
            "output_excerpt": "test result: ok. 1 passed",
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(root.join("src/parser.rs"), "fn parse_expr() {}").unwrap();
    nemesis_board::git_repo::ensure_repo(&root).unwrap();
    nemesis_board::git_repo::commit_worktree(&root, "fix parser with discipline").unwrap();
    let oid = nemesis_board::git_repo::head_commit_hex(&root)
        .expect("head")
        .expect("commit exists");
    let files = nemesis_board::git_repo::commit_changed_files(&root, &oid).unwrap();

    let out = super::render_discipline_evidence(&root, &oid, &files)
        .expect("变更集含 .discipline/ 必须注入");
    assert!(out.contains("纪律闭环证据"), "标题在场: {out}");
    assert!(out.contains("src/parser.rs:42"), "声明 root_cause 原文在场");
    assert!(out.contains("证伪记录 falsification-1.json"), "证伪1在场");
    assert!(out.contains("证伪记录 falsification-2.json"), "证伪2在场");
    assert!(out.contains("✅ 通过"), "证伪2通过态: {out}");
    assert!(out.contains("❌ 未通过"), "证伪1失败态: {out}");
    assert!(out.contains("cargo test parse_expr"), "证伪命令在场");
    assert!(out.contains("评审提示"), "抗糊弄二道闸评审提示在场");

    // 变更集不含.discipline/（非纪律任务）→ None 诚实跳过（不拿陈旧
    // 产物污染无关任务评审）。
    let non_disc: Vec<_> = files
        .iter()
        .filter(|(p, _)| !p.starts_with(".discipline/"))
        .cloned()
        .collect();
    assert!(super::render_discipline_evidence(&root, &oid, &non_disc).is_none());
    let _ = std::fs::remove_dir_all(&root);
}

// ---- S- 迟到评审守卫（showcase 复跑实证）----

#[test]
fn stale_review_guard_passes_in_review_and_discards_after_manual_move() {
    let (deps, _ws) = review_deps("s-o2-guard");
    let issue = issue_in_review(&deps.store, "守卫单测", "", "交付内容");

    // 单据仍在 in_review → 结论有效。
    assert!(
        super::review_still_relevant(&deps, issue.id, ReviewVerdict::Pass.as_str(), "子单验收"),
        "in_review 单据的评审结论应放行"
    );

    // 人工干预在先（cancel→reopen，实证路径）→ 结论丢弃 + 审计留痕。
    let reviewer = nemesis_board::Actor::agent("human-admin");
    deps.store
        .transition_issue(issue.id, IssueStatus::Cancelled, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::Backlog, &reviewer)
        .unwrap();
    assert!(
        !super::review_still_relevant(&deps, issue.id, ReviewVerdict::Pass.as_str(), "子单验收"),
        "非 in_review 单据的迟到结论必须丢弃"
    );
    // 状态未被守卫副作用改动。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Backlog
    );
    // 审计留痕：stale_review_discarded 决策已入账。
    let acts = deps.store.list_activity(issue.id).unwrap();
    let discarded = acts
        .iter()
        .find(|a| {
            a.action == "auto_decide"
                && a.details
                    .as_deref()
                    .unwrap_or("")
                    .contains("stale_review_discarded")
        })
        .expect("必须有 stale_review_discarded 审计条目");
    let details: serde_json::Value =
        serde_json::from_str(discarded.details.as_deref().unwrap_or("{}")).unwrap();
    assert_eq!(details["current_status"], "backlog");
    assert_eq!(details["verdict"], "PASS");
}

/// 复刻实证全链（showcase 复跑）：mock provider 在评审
/// LLM「在飞」期间执行人工 cancel→reopen（真实时序——起点校验时单据还在
/// in_review，结论返回时已被人工改走），并返回合法 PASS 结论 → 迟到 PASS
/// 必须整体让位：不落「验收通过」评论、不置 done、不重派（backlog→done
/// 是合法边，transition_issue 不挡——这正是必须显式复查的原因）。
#[tokio::test]
async fn stale_review_anchor_fail_yields_to_manual_intervention() {
    use nemesis_agent::r#loop::{AgentLoop, LlmMessage, LlmProvider, LlmResponse};
    use nemesis_agent::types::AgentConfig;

    struct StaleRaceProvider {
        store: Arc<nemesis_board::BoardStore>,
        issue_id: i64,
    }
    #[async_trait::async_trait]
    impl LlmProvider for StaleRaceProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<nemesis_agent::types::ChatOptions>,
            _tools: Vec<nemesis_agent::types::ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            // 模拟「评审在飞窗口内」的人工干预（幂等：只在仍 in_review 时改）。
            let human = nemesis_board::Actor::agent("human-admin");
            if self.store.get_issue(self.issue_id).unwrap().status == IssueStatus::InReview {
                self.store
                    .transition_issue(self.issue_id, IssueStatus::Cancelled, &human)
                    .unwrap();
                self.store
                    .transition_issue(self.issue_id, IssueStatus::Backlog, &human)
                    .unwrap();
            }
            // 返回合法 PASS 结论——结论本身完全成立（旧交付线程），
            // 但单据已归人工，迟到结论必须让位。
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: r#"{"verdict":"PASS","reasons":["自检对照成立"],"gap":""}"#.to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }

    let (mut deps, _ws) = review_deps("s-o2-fullchain");
    let issue = issue_in_review(&deps.store, "迟到评审让位", "", "## 结论\n交付完成");
    deps.store
        .insert_dispatch(
            "task-so2-1",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-so2-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();

    let provider = StaleRaceProvider {
        store: deps.store.clone(),
        issue_id: issue.id,
    };
    deps.moderator_loop = Arc::new(parking_lot::RwLock::new(None));
    *deps.moderator_loop.write() = Some(Arc::new(AgentLoop::new(
        Box::new(provider),
        AgentConfig::default(),
    )));

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("守卫让位是正常闭环，不报错");
    assert!(!reviewed, "迟到结论让位应返回未处置");

    // 状态停在 backlog：迟到 PASS 不置 done（实证的核心断言）。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Backlog,
        "人工 reopen 后迟到评审不得动状态"
    );
    // 派发数不变：无重派发车。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "迟到结论不得触发重派"
    );
    // 无任何处置评论（✅ 验收通过 / ❌ 重派）落库。
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("agent 验收通过") || c.content.contains("次重派")),
        "迟到结论不得落处置评论: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // 审计留痕可见（决策流可解释为什么这单没人管）。
    let acts = deps.store.list_activity(issue.id).unwrap();
    assert!(
        acts.iter().any(|a| a
            .details
            .as_deref()
            .unwrap_or("")
            .contains("stale_review_discarded")),
        "必须有 stale_review_discarded 审计留痕"
    );
}

// ===========================================================================
// 覆盖率补测（board_review.rs 未覆盖行 sweep）
//
// 复用既有夹具（review_deps / issue_in_review / seed_dispatch），新增脚本化
// mock LLM 注入 moderator_loop，把此前只有 cluster-uat 端到端才碰得到的
// LLM 门控路径（三态处置 / 解析失败漏斗 / 自检取证 / 父单收口 / 项目收口 /
// 收口总结）拉进进程内单测。
// ===========================================================================

/// 脚本化 mock LLM：按序弹出脚本项（Ok=返回文本 / Err=调用失败），耗尽后
/// 回落 `fallback`。`on_call` 可选副作用钩子（模拟评审在飞窗口的状态变化）。
struct ScriptedLlm {
    script: std::sync::Mutex<std::collections::VecDeque<Result<String, String>>>,
    fallback: String,
    on_call: Option<Box<dyn Fn() + Send + Sync>>,
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::LlmProvider for ScriptedLlm {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        _options: Option<nemesis_agent::types::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
        if let Some(hook) = &self.on_call {
            hook();
        }
        let next = self
            .script
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pop_front();
        let raw = match next {
            Some(Ok(text)) => text,
            Some(Err(e)) => return Err(e),
            None => self.fallback.clone(),
        };
        Ok(nemesis_agent::r#loop::LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: raw,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 捕获 prompt 的 mock LLM：把每次调用的消息全文存下来（注入段断言用），
/// 固定返回 `reply`。
pub(crate) struct CapturingLlm {
    pub(crate) prompts: std::sync::Mutex<Vec<String>>,
    pub(crate) reply: String,
    /// 技术总监机制计划批 6：总监深审 prompt（含「你是技术总监」+ 契约段）
    /// 命中时返回；None = 回落 reply（旧形态字节不变）。
    pub(crate) director_reply: Option<String>,
    /// 协商裁决 prompt（含 revision_directives 契约段）命中时返回；
    /// None = 回落 reply。
    pub(crate) negotiation_reply: Option<String>,
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::LlmProvider for CapturingLlm {
    async fn chat(
        &self,
        _model: &str,
        messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        _options: Option<nemesis_agent::types::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
        let joined = messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n---\n");
        self.prompts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(joined.clone());
        let content = if joined.contains("你是技术总监") && joined.contains("attribution") {
            self.director_reply
                .clone()
                .unwrap_or_else(|| self.reply.clone())
        } else if joined.contains("revision_directives") && joined.contains("裁决") {
            self.negotiation_reply
                .clone()
                .unwrap_or_else(|| self.reply.clone())
        } else {
            self.reply.clone()
        };
        Ok(nemesis_agent::r#loop::LlmResponse {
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

/// 合法评审 JSON（reasons 固定一条，gap 可控）。
pub(crate) fn review_json(verdict: &str, gap: &str) -> String {
    format!(r#"{{"verdict":"{verdict}","reasons":["系统原因甲"],"gap":"{gap}"}}"#)
}

/// Box 适配壳：AgentLoop::new 收 `Box<dyn LlmProvider>`，而测试侧要保留
/// Arc 句柄读捕获状态（prompts / script 剩量）——委托壳包一层再装箱。
struct SharedLlm(std::sync::Arc<dyn nemesis_agent::r#loop::LlmProvider>);

#[async_trait::async_trait]
impl nemesis_agent::r#loop::LlmProvider for SharedLlm {
    async fn chat(
        &self,
        model: &str,
        messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        options: Option<nemesis_agent::types::ChatOptions>,
        tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
        self.0.chat(model, messages, options, tools).await
    }
}

/// 把脚本化 provider 装进 moderator_loop（后置装配桥）。
/// 技术总监机制计划批 6：总监「判不可达成」结论 JSON——烧尽/预算熔断
/// 场景的测试适配（终局语义经总监审视后做出，与旧「烧尽即终局」断言
/// 对齐：终局仍发生，只是决策者从次数闸换成了总监审视）。
pub(crate) fn director_infeasible_reply() -> String {
    "{\"attribution\":\"architecture\",\"feasible\":false,\"remedy\":\"确认不可达成（测试锚点）\",\"directives\":[],\"evidence\":\"全部修正链档案显示无技术路径\"}".to_string()
}

pub(crate) fn attach_loop(
    deps: &BoardReviewDeps,
    provider: std::sync::Arc<dyn nemesis_agent::r#loop::LlmProvider>,
) {
    *deps.moderator_loop.write() = Some(Arc::new(nemesis_agent::r#loop::AgentLoop::new(
        Box::new(SharedLlm(provider)),
        nemesis_agent::types::AgentConfig::default(),
    )));
}

/// 写 board 配置（deps.home/config.json；load_board_flags 现读真相源）。
fn write_board_config(home: &std::path::Path, board_json: &str) {
    std::fs::write(
        home.join("config.json"),
        format!(r#"{{"board":{board_json}}}"#),
    )
    .unwrap();
}

/// in_review + 一条已完结派发（node-b）+ 交付汇报的标准待验单。
fn delivered_issue(
    store: &nemesis_board::BoardStore,
    name: &str,
    task: &str,
) -> nemesis_board::Issue {
    let issue = issue_in_review(store, name, "", "## 结论\n交付完成");
    seed_dispatch(store, task, issue.id, "node-b");
    issue
}

/// 指定创建者的待验单（admin 创建者用于 @人断言）。
fn issue_in_review_as(
    store: &nemesis_board::BoardStore,
    title: &str,
    creator: nemesis_board::Actor,
) -> nemesis_board::Issue {
    use nemesis_board::{IssueStatus, NewIssue};
    let reviewer = nemesis_board::Actor::agent("node-a");
    let issue = store
        .create_issue(NewIssue {
            title: title.to_string(),
            description: String::new(),
            priority: 2,
            creator,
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

// ---------- review_issue 入口闸（miss 457,477-478,486-490,522,549） ----------

#[tokio::test]
async fn sweep_skip_when_auto_review_disabled() {
    let (deps, _ws) = review_deps("sweep-auto-review-off");
    write_board_config(&deps.home, r#"{"auto_review":false}"#);
    let issue = issue_in_review(&deps.store, "总闸关闭", "", "交付");
    let before = deps.store.list_comments(issue.id).unwrap().len();
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("总闸关闭是诚实跳过，不报错");
    assert!(!reviewed, "auto_review=false 应跳过");
    // 跳过路径不落任何**评审**评论：在场评论维持夹具预置集不变。
    let after = deps.store.list_comments(issue.id).unwrap();
    assert_eq!(after.len(), before, "跳过路径不得新增评论");
}

#[tokio::test]
async fn sweep_skip_when_issue_not_in_review() {
    let (deps, _ws) = review_deps("sweep-status-gate");
    // backlog 单：write_back 与人工竞态时让位人工，不覆盖。
    let issue = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "还在backlog".to_string(),
            description: String::new(),
            priority: 2,
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("非 in_review 是诚实跳过");
    assert!(!reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        nemesis_board::IssueStatus::Backlog,
        "跳过路径不得动状态"
    );
}

#[tokio::test]
async fn sweep_worker_report_falls_back_to_latest_agent_comment() {
    // 任务卡回显 Delivery 不算交付：降级取最新 agent 文本评论。
    // 夹具不带预置交付（issue_in_review_as 只建到 in_review）——有合法
    // Delivery 在场时永远轮不到降级臂，场景必须成立降级前提。
    let (deps, _ws) = review_deps("sweep-echo-fallback");
    let issue = issue_in_review_as(
        &deps.store,
        "回显降级",
        nemesis_board::Actor::agent("node-a"),
    );
    // 追加一条回显 Delivery + 一条真实 agent 文本评论。
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: format!("{}\n任务卡原样抄回", nemesis_board::TASK_CARD_HEADER),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "实际完成情况说明：功能A已完成".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();

    let provider = Arc::new(CapturingLlm {
        director_reply: None,
        negotiation_reply: None,
        prompts: std::sync::Mutex::new(Vec::new()),
        reply: review_json("PASS", ""),
    });
    attach_loop(&deps, provider.clone());

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("降级评审必须闭环");
    assert!(reviewed);
    let prompts = provider.prompts.lock().unwrap().join("\n");
    assert!(
        prompts.contains("实际完成情况说明"),
        "降级路径应取最新 agent 文本评论为汇报"
    );
    // 回显 Delivery 不进「worker 汇报」槽（生产语义：只从交付输入剔除，
    // 评论线程仍保留在场作上下文——对全 prompt 负断言是错的）。
    let report_slot = prompts
        .split("## worker 汇报")
        .nth(1)
        .expect("prompt 必含 worker 汇报段")
        .split("\n## ")
        .next()
        .expect("报告段非空");
    assert!(
        report_slot.contains("实际完成情况说明"),
        "报告槽必须是降级 agent 评论: {report_slot}"
    );
    assert!(
        !report_slot.contains("任务卡原样抄回"),
        "任务卡回显不得混入交付输入槽: {report_slot}"
    );
}

// ---------- 二段评审证据注入（miss 571-575）+ F- 变更集注入（584-649） ----------

/// 搭一个带 git 仓库的项目档案目录（脚手架 + 基线 commit），返回 (root, base_oid)。
fn git_project_root(name: &str) -> (std::path::PathBuf, String) {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-review-sweep-proj-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    nemesis_board::archive::ensure_scaffold(&dir, 1, "p", "active").unwrap();
    nemesis_board::git_repo::ensure_repo(&dir).unwrap();
    std::fs::write(dir.join("common.h"), b"baseline\n").unwrap();
    let base = nemesis_board::git_repo::commit_worktree(&dir, "init baseline")
        .unwrap()
        .unwrap();
    (dir, base)
}

#[tokio::test]
async fn sweep_second_stage_evidence_is_injected_into_prompt() {
    let (deps, _ws) = review_deps("sweep-evidence-inject");
    let issue = delivered_issue(&deps.store, "二段证据注入", "t-sweep-ev-1");

    let provider = Arc::new(CapturingLlm {
        director_reply: None,
        negotiation_reply: None,
        prompts: std::sync::Mutex::new(Vec::new()),
        reply: review_json("PASS", ""),
    });
    attach_loop(&deps, provider.clone());

    let ctx = ReviewCtx {
        allow_selfcheck: false,
        evidence: Some("测试日志：assertion passed ×3".to_string()),
        retry: 0,
        exec_session_key: None,
    };
    let reviewed = review_issue(&deps, issue.id, ctx)
        .await
        .expect("二段评审闭环");
    assert!(reviewed);
    let prompts = provider.prompts.lock().unwrap().join("\n");
    assert!(
        prompts.contains("## 自检证据（执行 worker 取证回报）"),
        "二段评审 prompt 必须带证据段标题"
    );
    assert!(
        prompts.contains("assertion passed ×3"),
        "证据正文必须原样注入"
    );
}

#[tokio::test]
async fn sweep_merged_changeset_and_discipline_evidence_injected() {
    use nemesis_board::NewIssue;
    let (deps, _ws) = review_deps("sweep-merged-inject");
    let (root, _base) = git_project_root("merged-inject");
    let project = deps
        .store
        .create_project(
            "p",
            "d",
            None,
            "",
            "",
            Some(root.to_str().unwrap()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    // 变更集内容：文本文件（带内容节选）+ 二进制（只列清单）+ 纪律产物。
    std::fs::write(root.join("report.md"), "# 交付报告\n结论：完成\n").unwrap();
    std::fs::write(root.join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    std::fs::create_dir_all(root.join(".discipline")).unwrap();
    std::fs::write(
        root.join(".discipline/declaration.json"),
        r#"{"root_cause":"a.cpp:1"}"#,
    )
    .unwrap();
    std::fs::write(
        root.join(".discipline/falsification-1.json"),
        r#"{"run":1,"passed":true,"command":"cargo test x","output_excerpt":"ok"}"#,
    )
    .unwrap();
    std::fs::write(
        root.join(".discipline/waive-audit.jsonl"),
        r#"{"reason":"超范围","ts":"t"}"#,
    )
    .unwrap();
    let oid = nemesis_board::git_repo::commit_worktree(&root, "merge changeset")
        .unwrap()
        .unwrap();

    let issue = deps
        .store
        .create_issue(NewIssue {
            title: "变更集注入".to_string(),
            description: String::new(),
            priority: 2,
            creator: nemesis_board::Actor::agent("node-a"),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let reviewer = nemesis_board::Actor::agent("node-a");
    deps.store
        .transition_issue(issue.id, nemesis_board::IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(issue.id, nemesis_board::IssueStatus::InReview, &reviewer)
        .unwrap();
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "## 结论\n交付完成".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    // 系统合并记录（changeset_merged 活动，details 带 commit）——注入的触发键。
    deps.store
        .add_activity(
            issue.id,
            &nemesis_board::Actor::system("board"),
            crate::board::archive_ingest::ACTION_MERGED,
            Some(&serde_json::json!({ "commit": oid }).to_string()),
        )
        .unwrap();

    let provider = Arc::new(CapturingLlm {
        director_reply: None,
        negotiation_reply: None,
        prompts: std::sync::Mutex::new(Vec::new()),
        reply: review_json("PASS", ""),
    });
    attach_loop(&deps, provider.clone());

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("变更集注入评审闭环");
    assert!(reviewed);
    let prompts = provider.prompts.lock().unwrap().join("\n");
    assert!(
        prompts.contains("## 变更集合并结果（系统客观数据）"),
        "必须有合并结果证据段"
    );
    assert!(prompts.contains("report.md"), "清单须含文本文件名");
    assert!(prompts.contains("交付报告"), "文本文件须附 blob 内容节选");
    assert!(prompts.contains("未附内容"), "二进制文件须有诚实注记");
    assert!(
        prompts.contains("## 纪律闭环证据（系统客观数据）"),
        "变更集携带 .discipline/ 时必须注入纪律证据段"
    );
    assert!(prompts.contains("declaration.json"), "声明文件须呈现");
    assert!(
        prompts.contains("✅ 通过（exit 0）"),
        "证伪记录须按结构化呈现通过态"
    );
    assert!(prompts.contains("waive 审计"), "waive 留痕须呈现");
}

// 真机实证：旧节选上限 2000 字符把 PRD 截在「核心玩法
// 循环」开头，评审员以「未展示功能需求/非功能需求/逐条验收标准，无法对照
// 验收标准确认」确定性 UNSURE → max_unsure_streak 2 轮即停车。回归锁：
// 单文件 12000 字符预算内的交付文本全文呈现（2000 字之后的段落必须在场）。
#[tokio::test]
async fn sweep_merged_changeset_content_beyond_old_snippet_cap_is_injected() {
    use nemesis_board::NewIssue;
    let (deps, _ws) = review_deps("sweep-blob-cap");
    let (root, _base) = git_project_root("blob-cap");
    let project = deps
        .store
        .create_project(
            "p",
            "d",
            None,
            "",
            "",
            Some(root.to_str().unwrap()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    let mut body =
        String::from("# PRD 变体 A\n\n## 核心玩法循环\n开头的玩法描述。\n\n## 功能需求\n");
    while body.chars().count() < 3000 {
        body.push_str("- 需求条目：系统应支持网格建造与拆除。\n");
    }
    body.push_str("\n\n## 非功能需求\n渲染 60fps。\n\n## 验收标准\nGiven 玩家点击网格 When 放置建筑 Then 建筑出现在网格上。\n");
    assert!(body.chars().count() > 2000, "夹具须超过旧 2000 上限");
    // 生产同形：工作集 seed commit（gitignore 尊重 /docs/，走 commit_worktree）
    // + worker 变更集经 merge_changeset 合入（内存 index 绕 gitignore——真实
    // 的 docs/prd-variant-A.md 正是经此路径入库）。
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    let baseline = nemesis_board::git_repo::commit_worktree(&root, "工作集 seed")
        .unwrap()
        .expect("seed 工作集必有首笔 commit");
    let merged = nemesis_board::git_repo::merge_changeset(
        &root,
        &nemesis_board::git_repo::MergeInput {
            baseline_commit: baseline.clone(),
            upserts: vec![nemesis_board::git_repo::ChangesetFile {
                path: "docs/prd-variant-A.md".to_string(),
                content: body.into_bytes(),
                executable: false,
            }],
            deletions: vec![],
        },
    )
    .unwrap();
    let oid = match merged {
        nemesis_board::git_repo::MergeOutcome::Merged { commit_oid } => commit_oid,
        other => panic!("夹具合入须无冲突，实得 {other:?}"),
    };

    let issue = deps
        .store
        .create_issue(NewIssue {
            title: "长文档节选回归".to_string(),
            description: String::new(),
            priority: 2,
            creator: nemesis_board::Actor::agent("node-a"),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let reviewer = nemesis_board::Actor::agent("node-a");
    deps.store
        .transition_issue(issue.id, nemesis_board::IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(issue.id, nemesis_board::IssueStatus::InReview, &reviewer)
        .unwrap();
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "## 结论\n交付完成".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    deps.store
        .add_activity(
            issue.id,
            &nemesis_board::Actor::system("board"),
            crate::board::archive_ingest::ACTION_MERGED,
            Some(&serde_json::json!({ "commit": oid }).to_string()),
        )
        .unwrap();

    let provider = Arc::new(CapturingLlm {
        director_reply: None,
        negotiation_reply: None,
        prompts: std::sync::Mutex::new(Vec::new()),
        reply: review_json("PASS", ""),
    });
    attach_loop(&deps, provider.clone());

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("评审闭环");
    assert!(reviewed);
    let prompts = provider.prompts.lock().unwrap().join("\n");
    assert!(prompts.contains("docs/prd-variant-A.md"), "清单含交付文件");
    assert!(
        prompts.contains("## 功能需求") && prompts.contains("网格建造与拆除"),
        "旧 2000 上限之后的功能需求段必须注入: {}",
        &prompts[prompts.len().saturating_sub(3000)..]
    );
    assert!(
        prompts.contains("Then 建筑出现在网格上"),
        "文档尾部验收标准段必须注入"
    );
}

// ---------- render_discipline_evidence 退化形态（miss 1695-1696,1725-1742） ----------

#[test]
fn sweep_discipline_evidence_degenerate_forms_honest_notes() {
    let (root, _base) = git_project_root("discipline-degenerate");
    // 只提交一个非 JSON 的证伪记录（falsification-7 留在 files 列表但不在
    // commit 内 → 读取失败臂）。
    std::fs::create_dir_all(root.join(".discipline")).unwrap();
    std::fs::write(root.join(".discipline/falsification-2.json"), "不是json").unwrap();
    std::fs::write(root.join(".discipline/waive-audit.jsonl"), "{}\n").unwrap();
    let oid = nemesis_board::git_repo::commit_worktree(&root, "disc")
        .unwrap()
        .unwrap();

    let files = vec![
        (
            ".discipline/falsification-2.json".to_string(),
            "A".to_string(),
        ),
        (
            ".discipline/falsification-7.json".to_string(),
            "A".to_string(),
        ),
        (".discipline/waive-audit.jsonl".to_string(), "A".to_string()),
        ("src/main.rs".to_string(), "M".to_string()),
    ];
    let out = render_discipline_evidence(&root, &oid, &files).expect("有 .discipline/ 必须出段");
    assert!(
        out.contains("（变更集未携带或读取失败）"),
        "无 declaration.json 时须诚实注记"
    );
    assert!(out.contains("非 JSON，原文"), "解析失败的证伪记录须附原文");
    assert!(
        out.contains("（读取失败）"),
        "commit 内缺失的证伪记录须注记读取失败"
    );
    assert!(out.contains("waive 审计"), "waive 审计须呈现");
    // 无.discipline/ → None 诚实跳过。
    assert_eq!(
        render_discipline_evidence(&root, &oid, &[("src/lib.rs".to_string(), "M".to_string())]),
        None,
        "非纪律任务必须返回 None"
    );
}

// ---------- chain_token_usage_ds（miss 318-335） ----------

#[tokio::test]
async fn sweep_chain_token_usage_ds_sums_root_and_child_tasks() {
    use nemesis_data::RequestLog;
    let dir = std::env::temp_dir().join(format!("nb-sweep-tokchain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let ds = Arc::new(nemesis_data::DataStore::open(&dir.join("data.db")).unwrap());

    let creator = nemesis_board::Actor::agent("node-a");
    let root = store
        .create_issue(nemesis_board::NewIssue {
            title: "根任务".to_string(),
            description: String::new(),
            priority: 2,
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let child = store
        .create_issue(nemesis_board::NewIssue {
            title: "子任务".to_string(),
            description: String::new(),
            priority: 2,
            creator,
            parent_issue_id: Some(root.id),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch(
            "tok-root-1",
            root.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    store
        .insert_dispatch(
            "tok-child-1",
            child.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();

    let mk_log = |task: &str, input: i64, output: i64| RequestLog {
        id: 0,
        trace_id: String::new(),
        model: "m".into(),
        provider_type: String::new(),
        input_tokens: input,
        output_tokens: output,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        total_cost_usd: 0.0,
        latency_ms: 0,
        status_code: 200,
        error_message: None,
        is_streaming: false,
        created_at: 0,
        pricing_model: String::new(),
        input_cost_usd: 0.0,
        output_cost_usd: 0.0,
        cache_creation_cost_usd: 0.0,
        cache_read_cost_usd: 0.0,
        first_token_ms: None,
        session_key: format!("cluster_rpc:node-b/{task}"),
        reasoning_tokens: None,
    };
    ds.insert_request_log(&mk_log("tok-root-1", 150, 50))
        .unwrap();
    ds.insert_request_log(&mk_log("tok-child-1", 10, 5))
        .unwrap();
    ds.insert_request_log(&mk_log("unrelated", 999, 999))
        .unwrap();

    let total = chain_token_usage_ds(&ds, &store, root.id);
    assert_eq!(total, 215, "根 + 子任务的 token 必须聚合（无关任务不计）");
    // 无派发的单 = 0。
    let empty = store
        .create_issue(nemesis_board::NewIssue {
            title: "无派发".to_string(),
            description: String::new(),
            priority: 2,
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(chain_token_usage_ds(&ds, &store, empty.id), 0);
}

// ---------- run_review_llm（miss 1170-1193）/ run_review_panel（1216-1243） ----------

#[tokio::test]
async fn sweep_run_review_llm_call_failure_fails_immediately() {
    let (deps, _ws) = review_deps("sweep-llm-callfail");
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([Err(
                "网络断了".to_string()
            )])),
            fallback: review_json("PASS", ""),
            on_call: None,
        }),
    );
    let mut prompt = "评审一下".to_string();
    let agent_loop = deps.moderator_loop.read().clone().unwrap();
    let err = run_review_llm(
        &agent_loop,
        &mut prompt,
        ReviewToolMode::NoTools,
        nemesis_prompts::board::ReviewTier::Thorough,
        None,
        None,
        &[],
        None,
        None, // session_key_override（无人值守守卫键；测试 = None 历史行为）
    )
    .await
    .expect_err("调用失败必须报错");
    assert!(
        err.contains("LLM 调用失败") && err.contains("网络断了"),
        "调用失败错误文本须带分类前缀: {err}"
    );
}

#[tokio::test]
async fn sweep_run_review_llm_exhausts_three_parse_rounds() {
    let (deps, _ws) = review_deps("sweep-llm-parsefail");
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([
                Ok("第一轮乱码".to_string()),
                Ok("第二轮还是乱码".to_string()),
                Ok("第三轮依旧".to_string()),
            ])),
            fallback: String::new(),
            on_call: None,
        }),
    );
    let mut prompt = "评审一下".to_string();
    let agent_loop = deps.moderator_loop.read().clone().unwrap();
    let err = run_review_llm(
        &agent_loop,
        &mut prompt,
        ReviewToolMode::NoTools,
        nemesis_prompts::board::ReviewTier::Thorough,
        None,
        None,
        &[],
        None,
        None, // session_key_override（无人值守守卫键；测试 = None 历史行为）
    )
    .await
    .expect_err("3 轮解析全败必须报错");
    assert!(
        err.contains("连续 3 轮无法解析"),
        "解析失败错误文本须带轮数前缀: {err}"
    );
}

#[tokio::test]
async fn sweep_run_review_llm_retries_then_succeeds_and_readonly_mode() {
    let (deps, _ws) = review_deps("sweep-llm-retry");
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([
                Ok("乱码".to_string()),
                Ok(review_json("FAIL", "缺陷X")),
            ])),
            fallback: String::new(),
            on_call: None,
        }),
    );
    let mut prompt = "评审一下".to_string();
    // ReadOnly 模式（本机 worker 多轮取证面）照常走同一解析回灌。
    let agent_loop = deps.moderator_loop.read().clone().unwrap();
    let out = run_review_llm(
        &agent_loop,
        &mut prompt,
        ReviewToolMode::ReadOnly { max_turns: 3 },
        nemesis_prompts::board::ReviewTier::Thorough,
        None,
        None,
        &[],
        None,
        None, // session_key_override（无人值守守卫键；测试 = None 历史行为）
    )
    .await
    .expect("重试后必须成功");
    assert_eq!(out.verdict, nemesis_board::ReviewVerdict::Fail);
    assert_eq!(out.gap, "缺陷X");
}

#[tokio::test]
async fn sweep_run_review_panel_single_delegates_and_multi_aggregates() {
    let (mut deps, _ws) = review_deps("sweep-panel");
    // 单路：直接透传（与历史行为字节等价）。
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([Ok(review_json(
                "PASS", "",
            ))])),
            fallback: String::new(),
            on_call: None,
        }),
    );
    let agent_loop = deps.moderator_loop.read().clone().unwrap();
    let out = run_review_panel(
        &agent_loop,
        "评审一下",
        ReviewToolMode::NoTools,
        1,
        nemesis_prompts::board::ReviewTier::Thorough,
        None,
        None,
        &[],
        None,
        None, // session_key_override（无人值守守卫键；测试 = None 历史行为）
    )
    .await
    .expect("单路必须成功");
    assert_eq!(out.verdict, nemesis_board::ReviewVerdict::Pass);

    // 多路（3 检查员）：PASS/PASS/FAIL 分裂 → 全票通过制一票否决 →
    // Unsure + split_vote（判据不可判定，走修订阶梯，不猜）。
    deps.moderator_loop = Arc::new(parking_lot::RwLock::new(None));
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([
                Ok(review_json("PASS", "")),
                Ok(review_json("PASS", "")),
                Ok(review_json("FAIL", "缺陷")),
            ])),
            fallback: String::new(),
            on_call: None,
        }),
    );
    let agent_loop = deps.moderator_loop.read().clone().unwrap();
    let out = run_review_panel(
        &agent_loop,
        "评审一下",
        ReviewToolMode::NoTools,
        3,
        nemesis_prompts::board::ReviewTier::Thorough,
        None,
        None,
        &[],
        None,
        None, // session_key_override（无人值守守卫键；测试 = None 历史行为）
    )
    .await
    .expect("分裂票聚合必须成功");
    assert_eq!(out.verdict, nemesis_board::ReviewVerdict::Unsure);
    assert!(
        out.split_vote,
        "PASS/FAIL 两派在场 = 检查员分歧标记（判据不可判定）"
    );

    // 多路全败（2 检查员 × 3 轮乱码）：返回末路错误。
    deps.moderator_loop = Arc::new(parking_lot::RwLock::new(None));
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::new()),
            fallback: "全是乱码".to_string(),
            on_call: None,
        }),
    );
    let agent_loop = deps.moderator_loop.read().clone().unwrap();
    let err = run_review_panel(
        &agent_loop,
        "评审一下",
        ReviewToolMode::NoTools,
        2,
        nemesis_prompts::board::ReviewTier::Thorough,
        None,
        None,
        &[],
        None,
        None, // session_key_override（无人值守守卫键；测试 = None 历史行为）
    )
    .await
    .expect_err("全路解析失败必须报错");
    assert!(err.contains("连续 3 轮无法解析"), "got: {err}");
}

#[tokio::test]
async fn sweep_run_review_panel_overload_rejects_whole_batch_without_llm() {
    // 手法3：单 prompt 超 PANEL_MAX_INPUT_BYTES → 首次 try_submit 即
    // 类型化拒绝（overload 臂在 LLM 之前短路——不触模型、不部分执行）。
    let (deps, _ws) = review_deps("sweep-panel-overload");
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::new()),
            fallback: String::new(),
            on_call: None,
        }),
    );
    let big = "x".repeat(super::PANEL_MAX_INPUT_BYTES + 1);
    let agent_loop = deps.moderator_loop.read().clone().unwrap();
    let err = run_review_panel(
        &agent_loop,
        &big,
        ReviewToolMode::NoTools,
        3,
        nemesis_prompts::board::ReviewTier::Thorough,
        None,
        None,
        &[],
        None,
        None, // session_key_override（无人值守守卫键；测试 = None 历史行为）
    )
    .await
    .expect_err("字节超限必须全批拒绝");
    assert!(err.contains("面板过载"), "got: {err}");
    assert!(
        err.contains("rejected, not queued"),
        "类型化 Display 必须在场: {err}"
    );
    assert!(err.contains("8388608"), "字节上限事实在场: {err}");
}

// ===== review_issue LLM 语义臂全链（覆盖补齐） =====
//
// 既有锚点短路/注入段测试覆盖了 review_issue 的判定前半程；本节把
// 「LLM 结论 → 三态处置」后半程通过真 review_issue 链路钉死：AutoAccept
// 收货、UNSURE 转人工、预算耗尽转人工、预算内重派、调用失败诚实评论、
// unlimited 解析失败重派、 取证派发失败兜底、经验蒸馏。

fn decided_word(store: &nemesis_board::BoardStore, issue_id: i64) -> Option<String> {
    store
        .list_activity(issue_id)
        .ok()?
        .into_iter()
        .filter(|a| a.action == "auto_decide")
        .filter_map(|a| {
            a.details
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .and_then(|v| {
                    v.get("decision")
                        .and_then(|x| x.as_str())
                        .map(str::to_string)
                })
        })
        .next_back()
}

#[tokio::test]
async fn llm_pass_auto_accept_settles_via_review_chain() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("llm-pass-accept");
    write_board_config(&deps.home, r#"{"auto_accept":true}"#);
    let issue = delivered_issue(&deps.store, "语义通过自动收货", "t-llm-pass-1");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("PASS+auto_accept 全链闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Done,
        "PASS + auto_accept=true 必须落 done"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("auto_accept")
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("自动收货") && c.content.contains("系统原因甲")),
        "收货评论必须带理由渲染: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
}

// PASS + 显式 auto_accept=false 保持待人工（显式 false 语义保留；缺省
// 已翻转为 true——缺省臂由 auto_accept_default_true_* 回归锁覆盖）。
#[tokio::test]
async fn llm_pass_without_auto_accept_suggests_manual() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("llm-pass-manual");
    write_board_config(&deps.home, r#"{"auto_accept":false}"#);
    let issue = delivered_issue(&deps.store, "语义通过待人工", "t-llm-pass-2");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("PASS 默认配置闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "PASS + auto_accept=false 保持 in_review"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("suggest_manual")
    );
    assert!(
        deps.store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("验收通过，待人工确认")),
        "必须落待人工确认评论"
    );
}

// 缺省臂回归锁（终局收口 goal 批 3 缺省翻转）：config.board.json 缺席 →
// BoardFlagConfig::default 的 auto_accept=true 生效——PASS 全链自动收货，
// 最后一个人工闸在缺省形态下不再出现（显式 false 人工签字通道由
// llm_pass_without_auto_accept_suggests_manual 钉死）。
#[tokio::test]
async fn auto_accept_default_true_settles_pass_without_config() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("llm-pass-default-accept");
    // 刻意不写任何 board config：缺省即 auto_accept=true（board.rs default）。
    let issue = delivered_issue(&deps.store, "语义通过缺省收货", "t-llm-pass-3");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("PASS+缺省配置全链闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Done,
        "PASS + 缺省 config（auto_accept 缺省 true）必须落 done——待人工确认牌在缺省形态不再出现"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("auto_accept")
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("自动收货")),
        "缺省收货评论必须在场: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("验收通过，待人工确认")),
        "缺省形态不得再出待人工确认评论"
    );
}

#[tokio::test]
async fn llm_unsure_escalates_and_keeps_in_review() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("llm-unsure");
    let issue = delivered_issue(&deps.store, "语义无法定案", "t-llm-unsure-1");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("UNSURE", "证据不足"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("UNSURE 闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "UNSURE 转人工不重派"
    );
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 1);
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("escalate_human")
    );
    // 批 3 两层评论契约：事实评论（不带 ask 字样）+ 🎩 终局评论承载
    // 「请人工裁决」。
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("🤷 验收 agent 无法定案")),
        "必须落转人工事实评论"
    );
    assert!(
        comments.iter().any(|c| c.content.contains("请人工裁决")),
        "终局评论必须落裁决 ask（🎩 穷尽评论）"
    );
}

#[tokio::test]
async fn llm_fail_budget_exhausted_escalates_with_gap() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("llm-fail-budget0");
    write_board_config(&deps.home, r#"{"max_redispatch":0}"#);
    let issue = delivered_issue(&deps.store, "预算为零转人工", "t-llm-fail-1");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "缺口甲"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("FAIL+零预算闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "零预算 FAIL 转人工"
    );
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "零预算不重派"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let esc = comments
        .iter()
        .find(|c| c.content.contains("验收 agent 无法定案"))
        .expect("必须落转人工评论");
    assert!(
        esc.content.contains("重派预算已耗尽（0 次）") && esc.content.contains("缺口甲"),
        "预算耗尽评论必须带轮数与差距: {}",
        esc.content
    );
}

#[tokio::test]
async fn llm_fail_within_budget_redispatches_and_records() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("llm-fail-redispatch");
    let issue = delivered_issue(&deps.store, "预算内重派", "t-llm-fail-2");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "输出缺运行证明"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("FAIL+预算内闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        2,
        "预算内 FAIL 必须发第二次派发"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("redispatch")
    );
    // BUG-20261113-125 回归锁：成功路径「redispatch」审计恰一条（发车前
    // 不得有第两条），且带 target 字段（记录在派发成功后落）。
    let redispatch_rows: Vec<_> = deps
        .store
        .list_activity(issue.id)
        .unwrap()
        .into_iter()
        .filter(|a| a.action == "auto_decide")
        .filter(|a| {
            a.details
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .and_then(|v| {
                    v.get("decision")
                        .and_then(|x| x.as_str())
                        .map(str::to_string)
                })
                .as_deref()
                == Some("redispatch")
        })
        .collect();
    assert_eq!(
        redispatch_rows.len(),
        1,
        "成功重派路径 redispatch 审计必须恰一条（发车前预记=审计假象回归）: {redispatch_rows:?}"
    );
    assert!(
        redispatch_rows[0]
            .details
            .as_deref()
            .map(|d| d.contains("target"))
            .unwrap_or(false),
        "redispatch 审计必须带 target（派发成功后落）: {:?}",
        redispatch_rows[0].details
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let gap = comments
        .iter()
        .find(|c| c.content.contains("❌ agent 验收未通过"))
        .expect("必须落差距评论");
    assert!(
        gap.content.contains("第 1/2 次重派") && gap.content.contains("输出缺运行证明"),
        "差距评论必须带轮次与差距正文: {}",
        gap.content
    );
    // 重派臂发车后单据离开 in_review（dispatch_issue_core 联动）。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress
    );
}

// 批4-1 流级断言：❌ 臂落列——被评审派发行的 gaps_json 列 ≡ 评论清单镜像
//（评审面用 parse_gap_ledger 从 ❌ 评论解出的条目原样落列），gap_kind 对
// 「具体 FAIL 无 unknowns」为 None（只有清单、无分类的列语义活样），
// fail_class 列保持 NULL（评审面只管 gap_kind/gaps_json；worker 成功交付
// 无失败分类）。下一轮 prior_gaps 消费即从该列读取（列在手即权威，不再
// 回评论文本复活旧条目）。
#[tokio::test]
async fn v31_review_fail_arm_lands_gap_columns() {
    let (deps, _ws) = review_deps("v31-gap-columns");
    let issue = delivered_issue(&deps.store, "❌臂落列", "t-v31-cols-1");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "输出缺运行证明"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("FAIL+预算内闭环");
    assert!(reviewed);
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    assert_eq!(dispatches.len(), 2, "预算内 FAIL 必须发第二次派发");

    // 被评审的那行 = 首轮派发（评审节点落列时 dispatches.last() 即它）。
    let reviewed_row = &dispatches[0];
    assert_eq!(
        reviewed_row.fail_class.as_deref(),
        None,
        "评审面不写 fail_class 列（worker 成功交付无失败分类）"
    );
    assert_eq!(
        reviewed_row.gap_kind.as_deref(),
        None,
        "具体 FAIL 无 unknowns → classify_review_gap=None（只有清单、无分类）"
    );
    let gaps_json = reviewed_row
        .gaps_json
        .as_deref()
        .expect("❌ 臂必须落 gaps_json 列（评论清单的列镜像）");
    let ledger: Vec<nemesis_board::LedgerItem> =
        serde_json::from_str(gaps_json).expect("gaps_json 列必须是 LedgerItem JSON 数组");
    assert_eq!(ledger.len(), 1, "单缺口折叠为一条: {gaps_json}");
    assert_eq!(ledger[0].id, "G1");
    assert!(
        ledger[0].text.contains("输出缺运行证明"),
        "列条目必须含差距正文（≡评论清单镜像）: {}",
        ledger[0].text
    );

    // 列 ≡ 评论镜像：重新从库里的 ❌ 评论 parse 再序列化，与列逐字节一致。
    let comments = deps.store.list_comments(issue.id).unwrap();
    let fail_comment = comments
        .iter()
        .find(|c| c.content.contains("❌ agent 验收未通过"))
        .expect("必须落 ❌ 差距评论");
    let col_ledger = nemesis_board::parse_gap_ledger(&fail_comment.content);
    assert_eq!(
        serde_json::to_string(&col_ledger).unwrap(),
        gaps_json,
        "列必须 = parse_gap_ledger(❌评论) 逐字节镜像: 列={gaps_json} 评论={}",
        serde_json::to_string(&col_ledger).unwrap()
    );
}

#[tokio::test]
async fn llm_call_failure_posts_honest_review_failed_comment() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("llm-call-fail");
    let issue = delivered_issue(&deps.store, "调用失败诚实评论", "t-llm-callfail-1");
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([Err(
                "网络断了".to_string()
            )])),
            fallback: String::new(),
            on_call: None,
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("调用失败按诚实评论闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview
    );
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "调用失败默认配置不重派"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let note = comments
        .iter()
        .find(|c| c.content.contains("验收评审自身失败"))
        .expect("必须落评审自身失败评论");
    assert!(
        note.content.contains("LLM 调用失败") && note.content.contains("网络断了"),
        "调用失败必须带分类前缀原文（不得误报成 3 轮解析失败）: {}",
        note.content
    );
}

// ===== 交付证据闸 =====
//
// issue.requires_evidence（AC 含 file: 锚点建单自动置位）∪ 全局
// board.review.require_delivery_evidence：PASS 放行前强制校验最新派发
// 任务在 tasks.db deliveries 的记录在场（delivered/confirmed）；缺失 =
// 确定性降级 FAIL 走既有 FAIL 决策表（零新增分支）。夹具用
// with_workspace（tasks.db 在场）保证「缺失」是账本事实而非缺 db 巧合。

#[tokio::test]
async fn evidence_gate_missing_delivery_downgrades_pass_to_fail() {
    use nemesis_board::IssueStatus;

    let (deps, ws) = review_deps_taskdb("evidence-missing");
    // file: 锚点 + 实物在场 → 锚点过 → 进 LLM 臂拿 PASS → 闸降级。
    std::fs::create_dir_all(ws.join("out")).unwrap();
    std::fs::write(ws.join("out").join("result.md"), "产物").unwrap();
    // max_redispatch=0：降级 FAIL 直接转人工（file: 锚点本就进不了重派臂
    // —— 拓扑硬闸拒绝远端目标 + file: 锚点派发）。
    write_board_config(&deps.home, r#"{"max_redispatch":0}"#);
    let issue = issue_in_review(
        &deps.store,
        "缺交付证据降级",
        "[CHECK] file:out/result.md exists",
        "## 结论\n交付完成",
    );
    assert!(
        issue.requires_evidence,
        "AC 含 file: 锚点建单自动置位 requires_evidence"
    );
    seed_dispatch(&deps.store, "t-evidence-miss", issue.id, "node-b");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("降级 FAIL 走既有决策表闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "零预算 + 降级 FAIL = 转人工（不凭自然语言 PASS 进 done）"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("escalate_human"),
        "降级 FAIL 必须走既有 FAIL 决策表（零预算 → 转人工），无新分支"
    );
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "降级路径不额外派发"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("交付证据闸")),
        "必须落交付证据闸留痕评论: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        comments.iter().any(|c| c.content.contains("缺交付证据")),
        "差距正文必须带「缺交付证据」前缀: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn evidence_gate_present_delivery_passes_and_anchor_summary_merged() {
    use nemesis_board::IssueStatus;

    let (deps, ws) = review_deps_taskdb("evidence-present");
    std::fs::create_dir_all(ws.join("out")).unwrap();
    std::fs::write(ws.join("out").join("result.md"), "产物").unwrap();
    write_board_config(&deps.home, r#"{"auto_accept":true}"#);
    let issue = issue_in_review(
        &deps.store,
        "交付记录在场放行",
        "[CHECK] file:out/result.md exists",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "t-evidence-hit", issue.id, "node-b");
    // worker 回调已落账（生产权威 = peer_chat 回调收据的 branch_delivery_inner：
    // kind=branch、幂等键=`{task_id}:branch`、payload = delivery JSON **直接形态**
    // —— B 根修：旧夹具想象的 cluster_result+嵌套形态在生产
    // 从未成立，on_complete 零接线）。capture：commit/tree 不可变交付点 +
    // patch_path 留底，空壳行不满足闸。
    deps.cluster
        .task_db()
        .unwrap()
        .record_delivery(
            "branch",
            None,
            "t-evidence-hit:branch",
            &serde_json::json!({
                "commit": "evidencecommit01",
                "tree": "evidencetree01",
                "patch_truncated": false,
                "patch_path": "logs/deliveries/t-evidence-hit.patch"
            }),
            false,
        )
        .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("交付在场 PASS 全链闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Done,
        "交付记录在场 → 闸放行 → auto_accept 落 done"
    );
    assert!(
        !deps
            .store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("交付证据闸")),
        "在场时不得落降级留痕评论"
    );
    // anchor_summary 注记：锚点双检结果已合并进交付 payload（审计单行可
    // 读），且浅合并不覆盖既有键（读生产真相源 branch 行——
    // A 根修：裸键查不到 branch 行，注记自上线起从未工作过）。
    let rec = deps
        .cluster
        .task_db()
        .unwrap()
        .delivery_by_key("t-evidence-hit:branch")
        .unwrap()
        .expect("交付记录在场");
    assert_eq!(
        rec.payload["commit"], "evidencecommit01",
        "浅合并保留既有 payload 键"
    );
    assert_eq!(
        rec.payload["anchor_summary"]["passed"],
        serde_json::Value::Bool(true),
        "锚点双检通过摘要必须注记进交付 payload: {}",
        rec.payload
    );
    assert_eq!(rec.payload["anchor_summary"]["total"], serde_json::json!(1));
    assert!(
        rec.payload["anchor_summary"]["detail"]
            .as_str()
            .unwrap()
            .contains("result.md"),
        "摘要明细含锚点目标: {}",
        rec.payload["anchor_summary"]["detail"]
    );
}

#[tokio::test]
async fn evidence_gate_global_switch_applies_to_plain_issues() {
    use nemesis_board::IssueStatus;

    let (deps, _ws) = review_deps_taskdb("evidence-global");
    // 普通 AC（无 file: 锚点）→ requires_evidence 不置位；全局开关加码。
    write_board_config(
        &deps.home,
        r#"{"max_redispatch":0,"review":{"require_delivery_evidence":true}}"#,
    );
    let issue = issue_in_review(
        &deps.store,
        "全局交付证据加码",
        "普通文字验收标准",
        "## 结论\n交付完成",
    );
    assert!(
        !issue.requires_evidence,
        "无 file: 锚点不置位（全局闸是加码不是替代）"
    );
    seed_dispatch(&deps.store, "t-evidence-global", issue.id, "node-b");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("全局开关降级闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "全局开关 + 无交付记录 → PASS 降级 FAIL → 零预算转人工"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("escalate_human")
    );
    assert!(
        deps.store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("交付证据闸")),
        "全局开关路径同样落降级留痕评论"
    );
}

// ===== 结构完整性升级（二轮复评）：空壳记录不再满足闸 =====
//
// 完成回调无条件记账（payload 可为 Null），「记录在场」不足以证明走了
// 交付管线。闸升级：payload.delivery 必须在场 + commit/tree 非空 +
// 截断必有 patch_path 留底；缺口文案分档。版本绑定 = 最新派发 task_id。

/// 全局开关 + 普通单 + 指定交付 payload 的公共夹具（PASS 臂直通断言用）。
async fn evidence_gate_fixture(
    payload: serde_json::Value,
    tag: &str,
) -> (BoardReviewDeps, std::path::PathBuf, i64) {
    let (deps, ws) = review_deps_taskdb(tag);
    write_board_config(
        &deps.home,
        r#"{"auto_accept":true,"review":{"require_delivery_evidence":true}}"#,
    );
    let issue = issue_in_review(
        &deps.store,
        &format!("证据结构 {tag}"),
        "普通文字验收标准",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, &format!("t-{tag}"), issue.id, "node-b");
    deps.cluster
        .task_db()
        .unwrap()
        .record_delivery("cluster_result", None, &format!("t-{tag}"), &payload, false)
        .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );
    (deps, ws, issue.id)
}

#[tokio::test]
async fn evidence_gate_null_payload_shell_row_downgrades() {
    use nemesis_board::IssueStatus;

    // Null 空壳行（完成回调无条件记账的最坏形态）：记录在场但无 delivery
    // 结构 → 不再满足闸，降级 FAIL（预算内自动重派 self 重跑任务）。
    let (deps, _ws, issue_id) =
        evidence_gate_fixture(serde_json::Value::Null, "evidence-null-shell").await;
    let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
        .await
        .expect("空壳行降级闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue_id).unwrap().status,
        IssueStatus::InProgress,
        "Null 空壳 payload 不得再当交付证据（PASS 降级 FAIL → 预算内重派 self 重跑）"
    );
    let comments = deps.store.list_comments(issue_id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("无 delivery 结构")),
        "缺口文案必须指明 delivery 结构缺席: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn evidence_gate_truncated_with_patch_path_passes() {
    use nemesis_board::IssueStatus;

    // 截断 + patch_path 留底在场：结构完整 → 放行（契约：截断必有留底）。
    let (deps, _ws, issue_id) = evidence_gate_fixture(
        serde_json::json!({
            "node": "node-b",
            "delivery": {
                "commit": "trunccommit01",
                "tree": "trunctree01",
                "patch_truncated": true,
                "patch_path": "logs/deliveries/t-evidence-trunc-ok.patch"
            }
        }),
        "evidence-trunc-ok",
    )
    .await;
    let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
        .await
        .expect("截断有留底放行闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue_id).unwrap().status,
        IssueStatus::Done,
        "截断 + patch_path 留底 = 结构完整 → 闸放行 → auto_accept 落 done"
    );
}

#[tokio::test]
async fn evidence_gate_truncated_without_patch_path_downgrades() {
    use nemesis_board::IssueStatus;

    // 截断但无 patch_path（契约破坏形态）：降级 FAIL。
    let (deps, _ws, issue_id) = evidence_gate_fixture(
        serde_json::json!({
            "node": "node-b",
            "delivery": {
                "commit": "truncnoleave1",
                "tree": "truncnoleavt1",
                "patch_truncated": true
            }
        }),
        "evidence-trunc-bad",
    )
    .await;
    let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
        .await
        .expect("截断无留底降级闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue_id).unwrap().status,
        IssueStatus::InProgress,
        "截断无留底 = 结构不完整 → 降级 FAIL → 预算内重派 self 重跑"
    );
    let comments = deps.store.list_comments(issue_id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("patch_path")),
        "缺口文案必须指明留底缺失: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn evidence_gate_stale_attempt_record_does_not_satisfy() {
    use nemesis_board::IssueStatus;

    // 版本绑定：记录挂在旧派发 task_id 名下，最新派发无账 → 闸按最新锚查
    // 账本 → FAIL（评估方「产物属于旧 attempt」的确定性镜像）。
    let (deps, _ws) = review_deps_taskdb("evidence-stale");
    write_board_config(
        &deps.home,
        r#"{"max_redispatch":0,"review":{"require_delivery_evidence":true}}"#,
    );
    let issue = issue_in_review(
        &deps.store,
        "旧 attempt 记录不背书",
        "普通文字验收标准",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "t-evidence-stale-old", issue.id, "node-b");
    seed_dispatch(&deps.store, "t-evidence-stale-new", issue.id, "node-b");
    // 完整交付结构挂在旧 attempt 名下——结构再完整也满足不了新锚。
    deps.cluster
        .task_db()
        .unwrap()
        .record_delivery(
            "cluster_result",
            None,
            "t-evidence-stale-old",
            &serde_json::json!({
                "node": "node-b",
                "delivery": {
                    "commit": "stalecommit01",
                    "tree": "staletree01",
                    "patch_truncated": false,
                    "patch_path": "logs/deliveries/t-evidence-stale-old.patch"
                }
            }),
            false,
        )
        .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("旧 attempt 绑定降级闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "旧 attempt 记录不满足最新派发锚 → 降级 FAIL → 转人工"
    );
}

// ===== typed 证据块 =====
//
// delivery.files / delivery.checks 在场时无论开关都验形态（path 复用
// anchor 形态闸 + sha256 64-hex + checks wire 契约）；缺席块行为不变。
// 严格闸 board.review.evidence_typed_required（默认 false）：true 后
// files 必须在场（git tree diff 确定性派生，缺席 = 证据面残缺）；checks
// 恒可选（没跑检查 = 诚实的事实陈述，强制会诱发造值）。

/// 合法 typed 块样例（files 1 条 + checks 1 条，形态全合规）。
fn typed_blocks_json() -> serde_json::Value {
    serde_json::json!({
        "node": "node-b",
        "delivery": {
            "commit": "typedcommit01",
            "tree": "typedtree001",
            "patch_truncated": false,
            "patch_path": "logs/deliveries/t-typed-ok.patch",
            "files_changed": 1,
            "files": [
                {"path": "src/lib.rs", "sha256": "0123abcd".repeat(8)}
            ],
            "checks": [
                {"tool": "exec", "cmd": "cargo test -p demo", "ok": true, "summary": "5 passed"}
            ]
        }
    })
}

// 回归锁（原诊断探针翻转）：真实「纯删除」交付在后是完整的证据面——
// capture 侧 files 恒序列化且含 delete 条目（old_sha256 承载证据），形态闸
// kind 分臂放行，评审通过离开 InReview。
#[tokio::test]
async fn deletion_only_capture_satisfies_strict_evidence_gate() {
    let tmp = tempfile::tempdir().unwrap();
    git2::Repository::init(tmp.path()).unwrap();
    std::fs::write(tmp.path().join("obsolete.txt"), "obsolete\n").unwrap();
    let cp = Arc::new(nemesis_agent::checkpoint::CheckpointStore::new(
        None,
        tmp.path().to_path_buf(),
    ));
    cp.begin(1, "review deletion baseline");
    let base = cp.current_tree_hex().unwrap();
    std::fs::remove_file(tmp.path().join("obsolete.txt")).unwrap();
    let delivery = crate::delivery::delivery_gate::capture_task_delivery_with_store(
        &cp,
        "t-review-delete-only",
        Some(&base),
        "node-b",
        Vec::new(),
        None,
    )
    .unwrap();
    assert_eq!(delivery["files_changed"], 1);
    let files = delivery["files"]
        .as_array()
        .expect("files 恒序列化（R5 契约）");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["path"], "obsolete.txt");
    assert_eq!(files[0]["kind"], "delete");
    assert!(
        files[0].get("sha256").is_none(),
        "delete 无新内容可哈希（sha256 空串不序列化）"
    );
    assert_eq!(
        files[0]["old_sha256"].as_str().unwrap().len(),
        64,
        "old_sha256 = 变更前 blob 摘要"
    );
    let (deps, _ws, id) = evidence_gate_fixture(
        serde_json::json!({"node":"node-b", "delivery":delivery}),
        "review-delete-only",
    )
    .await;
    write_board_config(
        &deps.home,
        r#"{"auto_accept":true,"review":{"require_delivery_evidence":true,"evidence_typed_required":true}}"#,
    );
    review_issue(&deps, id, ReviewCtx::first_stage())
        .await
        .unwrap();
    assert_eq!(
        deps.store.get_issue(id).unwrap().status,
        nemesis_board::IssueStatus::Done,
        "纯删除交付 = 完整证据 → 闸放行 → auto_accept 落 done"
    );
}

#[tokio::test]
async fn evidence_typed_blocks_valid_shape_passes() {
    use nemesis_board::IssueStatus;

    let (deps, _ws, issue_id) = evidence_gate_fixture(typed_blocks_json(), "typed-ok").await;
    let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
        .await
        .expect("typed 块合法放行闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue_id).unwrap().status,
        IssueStatus::Done,
        "files/checks 形态全合规 → 闸放行 → auto_accept 落 done"
    );
}

#[tokio::test]
async fn evidence_typed_files_bad_sha256_shape_fails() {
    use nemesis_board::IssueStatus;

    let mut payload = typed_blocks_json();
    payload["delivery"]["files"][0]["sha256"] = serde_json::json!("nothex");
    let (deps, _ws, issue_id) = evidence_gate_fixture(payload, "typed-badsha").await;
    let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
        .await
        .expect("sha256 形态坏降级闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue_id).unwrap().status,
        IssueStatus::InProgress,
        "sha256 非 64-hex = 形态非法 → 降级 FAIL → 预算内重派 self"
    );
    assert!(
        deps.store
            .list_comments(issue_id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("typed files 块形态非法")),
        "缺口文案必须指明 files 形态非法: {:?}",
        deps.store
            .list_comments(issue_id)
            .unwrap()
            .iter()
            .map(|c| &c.content)
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn evidence_typed_files_escape_path_fails() {
    use nemesis_board::IssueStatus;

    // `..` 越界组件（anchor 形态闸同源拒绝）与盘符形态双臂都 FAIL。
    for (tag, bad_path) in [
        ("typed-dotdot", "../../etc/passwd"),
        ("typed-drive", "C:\\evil.txt"),
    ] {
        let mut payload = typed_blocks_json();
        payload["delivery"]["files"][0]["path"] = serde_json::json!(bad_path);
        let (deps, _ws, issue_id) = evidence_gate_fixture(payload, tag).await;
        let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
            .await
            .expect("越界 path 降级闭环");
        assert!(reviewed);
        assert_eq!(
            deps.store.get_issue(issue_id).unwrap().status,
            IssueStatus::InProgress,
            "非法 path「{bad_path}」必须 FAIL（预算内重派 self）"
        );
        assert!(
            deps.store
                .list_comments(issue_id)
                .unwrap()
                .iter()
                .any(|c| c.content.contains("typed files 块形态非法")),
            "非法 path「{bad_path}」落形态非法留痕"
        );
    }
}

#[tokio::test]
async fn evidence_typed_files_non_array_fails() {
    use nemesis_board::IssueStatus;

    // 键在场但非数组 = 形态非法（不静默滑过）。
    let mut payload = typed_blocks_json();
    payload["delivery"]["files"] = serde_json::json!("not-an-array");
    let (deps, _ws, issue_id) = evidence_gate_fixture(payload, "typed-nonarray").await;
    let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
        .await
        .expect("非数组 files 降级闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue_id).unwrap().status,
        IssueStatus::InProgress,
        "files 非数组 = 形态非法 → FAIL（预算内重派 self）"
    );
    assert!(
        deps.store
            .list_comments(issue_id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("必须是数组")),
        "缺口文案必须指明数组形态要求"
    );
}

#[tokio::test]
async fn evidence_typed_checks_bad_entry_fails() {
    use nemesis_board::IssueStatus;

    // checks 条目缺 ok / 空 cmd 两种坏形态都 FAIL。
    for (tag, mut_entry) in [
        (
            "typed-check-noOk",
            serde_json::json!({"tool":"exec","cmd":"cargo test","summary":"x"}),
        ),
        (
            "typed-check-emptyCmd",
            serde_json::json!({"tool":"exec","cmd":"   ","ok":true,"summary":"x"}),
        ),
    ] {
        let mut payload = typed_blocks_json();
        payload["delivery"]["checks"][0] = mut_entry;
        let (deps, _ws, issue_id) = evidence_gate_fixture(payload, tag).await;
        let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
            .await
            .expect("checks 坏形态降级闭环");
        assert!(reviewed);
        assert_eq!(
            deps.store.get_issue(issue_id).unwrap().status,
            IssueStatus::InProgress,
            "checks 条目坏形态（{tag}）必须 FAIL（预算内重派 self）"
        );
        assert!(
            deps.store
                .list_comments(issue_id)
                .unwrap()
                .iter()
                .any(|c| c.content.contains("typed checks 块形态非法")),
            "checks 坏形态（{tag}）落形态非法留痕"
        );
    }
}

#[tokio::test]
async fn evidence_typed_absent_with_strict_on_fails() {
    use nemesis_board::IssueStatus;

    // 严格闸开 + files 缺席（旧形态交付）= FAIL：git 交付都应可派生
    // files，缺席 = 证据面残缺。checks 缺席照常可选（不因 checks 拦人）。
    let (deps, _ws, issue_id) = evidence_gate_fixture(
        serde_json::json!({
            "node": "node-b",
            "delivery": {
                "commit": "strictnocommit",
                "tree": "strictnotree01",
                "patch_truncated": false,
                "patch_path": "logs/deliveries/t-typed-strict.patch"
            }
        }),
        "typed-strict-absent",
    )
    .await;
    // 夹具配置之上翻严格闸（评审时读盘，后写生效）。
    write_board_config(
        &deps.home,
        r#"{"auto_accept":true,"review":{"require_delivery_evidence":true,"evidence_typed_required":true}}"#,
    );
    let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
        .await
        .expect("严格闸 files 缺席降级闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue_id).unwrap().status,
        IssueStatus::InProgress,
        "严格闸开 + files 缺席 → FAIL → 预算内重派 self 重跑"
    );
    assert!(
        deps.store
            .list_comments(issue_id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("交付缺类型化证据块")),
        "缺口文案必须指明 typed 块缺席: {:?}",
        deps.store
            .list_comments(issue_id)
            .unwrap()
            .iter()
            .map(|c| &c.content)
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn evidence_typed_absent_with_strict_off_passes() {
    use nemesis_board::IssueStatus;

    // 严格闸关（默认）+ files/checks 全缺席 = 旧形态照常放行（加法演进，
    // 存量行为不变的回归锁）。
    let (deps, _ws, issue_id) = evidence_gate_fixture(
        serde_json::json!({
            "node": "node-b",
            "delivery": {
                "commit": "legacycommit1",
                "tree": "legacytree01",
                "patch_truncated": false,
                "patch_path": "logs/deliveries/t-typed-legacy.patch"
            }
        }),
        "typed-legacy-ok",
    )
    .await;
    let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
        .await
        .expect("严格闸关缺席放行闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue_id).unwrap().status,
        IssueStatus::Done,
        "默认闸关 + typed 块缺席 = 旧形态照常放行（烧入期零行为变化）"
    );
}

// ===== 外循环：版本绑定 + 必检计划 + coding_delivery =====

#[tokio::test]
async fn check_plan_unran_item_downgrades_pass_to_fail() {
    use nemesis_board::IssueStatus;

    // 计划项（AC 反引号命令）在 delivery.checks 里没有对应执行记录 →
    // PASS 降级 FAIL（SKIP≠PASS）→ 零预算转人工。
    let (deps, _ws) = review_deps_taskdb("checkplan-unran");
    write_board_config(
        &deps.home,
        r#"{"max_redispatch":0,"review":{"require_delivery_evidence":true,"require_check_plan":true}}"#,
    );
    let issue = issue_in_review(
        &deps.store,
        "必检计划未跑降级",
        "完成后运行 `cargo test -p demo` 验证。",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "t-checkplan-unran", issue.id, "node-b");
    // 交付在场但 checks 只跑了别的东西——计划项没跑（结构完整，证据失实）。
    deps.cluster
        .task_db()
        .unwrap()
        .record_delivery(
            "cluster_result",
            None,
            "t-checkplan-unran",
            &serde_json::json!({
                "node": "node-b",
                "delivery": {
                    "commit": "cpunrancommit",
                    "tree": "cpunrantree1",
                    "patch_truncated": false,
                    "patch_path": "logs/deliveries/t-checkplan-unran.patch",
                    "checks": [
                        {"tool": "exec", "cmd": "npm run build", "ok": true, "summary": "built"}
                    ]
                }
            }),
            false,
        )
        .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("必检未跑降级闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "计划内必检项未跑 → PASS 降级 FAIL → 零预算转人工"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("必检计划闸")),
        "必须落必检计划闸留痕评论: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("cargo test -p demo") && c.content.contains("未执行")),
        "留痕必须列出未执行的计划项: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn check_plan_failed_run_downgrades_pass_to_fail() {
    use nemesis_board::IssueStatus;

    // 计划项跑了但失败 → 同样降级（失败也是事实，PASS 不得越过）。
    let (deps, _ws) = review_deps_taskdb("checkplan-failed");
    write_board_config(
        &deps.home,
        r#"{"max_redispatch":0,"review":{"require_delivery_evidence":true,"require_check_plan":true}}"#,
    );
    let issue = issue_in_review(
        &deps.store,
        "必检计划失败降级",
        "完成后运行 `cargo test -p demo` 验证。",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "t-checkplan-failed", issue.id, "node-b");
    deps.cluster
        .task_db()
        .unwrap()
        .record_delivery(
            "cluster_result",
            None,
            "t-checkplan-failed",
            &serde_json::json!({
                "node": "node-b",
                "delivery": {
                    "commit": "cpfailcommit",
                    "tree": "cpfailtree01",
                    "patch_truncated": false,
                    "patch_path": "logs/deliveries/t-checkplan-failed.patch",
                    "checks": [
                        {"tool": "exec", "cmd": "cargo test -p demo", "ok": false, "summary": "3 failed"}
                    ]
                }
            }),
            false,
        )
        .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("必检失败降级闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "计划项执行失败 → PASS 降级 FAIL → 转人工"
    );
    assert!(
        deps.store.list_comments(issue.id).unwrap().iter().any(|c| c
            .content
            .contains("必检计划闸")
            && c.content.contains("❌")
            && c.content.contains("cargo test -p demo")),
        "留痕必须区分「执行失败」（❌）与「未执行」（⏭）"
    );
}

#[tokio::test]
async fn check_plan_covered_allows_auto_accept_and_coding_delivery_row() {
    use nemesis_board::IssueStatus;

    // 计划项有通过证据 → 闸放行 → auto_accept 落 done；coding_delivery
    // 整包行 round-trip（证据索引 + 终态结论一处可查）。
    let (deps, _ws) = review_deps_taskdb("checkplan-ok");
    write_board_config(
        &deps.home,
        r#"{"auto_accept":true,"review":{"require_delivery_evidence":true,"require_check_plan":true}}"#,
    );
    let issue = issue_in_review(
        &deps.store,
        "必检计划覆盖放行",
        "完成后运行 `cargo test -p demo` 验证。",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "t-checkplan-ok", issue.id, "node-b");
    deps.cluster
        .task_db()
        .unwrap()
        .record_delivery(
            "cluster_result",
            None,
            "t-checkplan-ok",
            &serde_json::json!({
                "node": "node-b",
                "delivery": {
                    "commit": "cpokcommit",
                    "tree": "cpoktree01",
                    "base_tree": "cpokbase01",
                    "patch_truncated": false,
                    "patch_path": "logs/deliveries/t-checkplan-ok.patch",
                    "repo_base_sha": "a".repeat(40),
                    "checks": [
                        // token 边界覆盖：跑得比计划更细（lib）也算覆盖
                        //（BUG-20261202-013 后语义：token 序列包含仍覆盖，
                        // 同 token 粘连的相邻名命令才被拒）。
                        {"tool": "exec", "cmd": "cargo test -p demo --lib", "ok": true, "summary": "5 passed"}
                    ],
                    "checks_binds": {
                        "base_tree": "cpokbase01",
                        "head_tree": "cpoktree01"
                    }
                }
            }),
            false,
        )
        .unwrap();
    let provider = Arc::new(CapturingLlm {
        director_reply: None,
        negotiation_reply: None,
        prompts: std::sync::Mutex::new(Vec::new()),
        reply: review_json("PASS", ""),
    });
    attach_loop(&deps, provider.clone());

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("必检覆盖放行闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Done,
        "计划项有通过证据 → 闸放行 → auto_accept 落 done"
    );
    // 对账表注入评审 prompt（系统客观数据；评审 agent 读表不凭自述）。
    let prompts = provider.prompts.lock().unwrap().join("\n");
    assert!(
        prompts.contains("必检计划对账") && prompts.contains("cargo test -p demo"),
        "评审 prompt 必须带必检对账表: {prompts}"
    );
    // coding_delivery 整包行 round-trip。
    let db = deps.cluster.task_db().unwrap();
    let rec = db
        .delivery_by_key("t-checkplan-ok:coding_delivery")
        .unwrap()
        .expect("整包行在场");
    assert_eq!(rec.kind, "coding_delivery");
    assert_eq!(rec.payload["task_id"], "t-checkplan-ok");
    assert_eq!(rec.payload["verdict"], "PASS");
    assert_eq!(rec.payload["branch_key"], "t-checkplan-ok:branch");
    assert_eq!(rec.payload["checks_count"], serde_json::json!(1));
    assert_eq!(
        rec.payload["patch_path"], "logs/deliveries/t-checkplan-ok.patch",
        "证据索引字段从 delivery 对象投影"
    );
    assert_eq!(
        rec.payload["repo_base_sha"],
        "a".repeat(40),
        "版本链「基于哪个 SHA」随包入账"
    );
    assert!(
        rec.payload["anchor_summary"].is_null(),
        "无锚点单诚实 Null（不造空壳摘要）"
    );
}

#[tokio::test]
async fn evidence_binds_mismatch_fails() {
    use nemesis_board::IssueStatus;

    // 版本绑定交叉对账：binds.base_tree ≠ delivery.base_tree 或
    // binds.head_tree ≠ delivery.tree = 证据失真 → FAIL（双臂）。
    for (tag, binds) in [
        (
            "binds-bad-head",
            serde_json::json!({"base_tree": "cpokbase01", "head_tree": "staleoldtree"}),
        ),
        (
            "binds-bad-base",
            serde_json::json!({"base_tree": "foreignbase", "head_tree": "cpoktree01"}),
        ),
    ] {
        let payload = serde_json::json!({
            "node": "node-b",
            "delivery": {
                "commit": "cpbindcommit",
                "tree": "cpoktree01",
                "base_tree": "cpokbase01",
                "patch_truncated": false,
                "patch_path": "logs/deliveries/t-binds.patch",
                "checks": [
                    {"tool": "exec", "cmd": "cargo test -p demo", "ok": true, "summary": "5 passed"}
                ],
                "checks_binds": binds,
            }
        });
        let (deps, _ws, issue_id) = evidence_gate_fixture(payload, tag).await;
        let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
            .await
            .expect("binds 失真降级闭环");
        assert!(reviewed);
        assert_eq!(
            deps.store.get_issue(issue_id).unwrap().status,
            IssueStatus::InProgress,
            "{tag}：binds 与 capture 元数据不一致必须 FAIL（预算内重派 self）"
        );
        assert!(
            deps.store
                .list_comments(issue_id)
                .unwrap()
                .iter()
                .any(|c| c.content.contains("版本绑定不一致")),
            "{tag}：缺口文案必须指明版本绑定不一致"
        );
    }
}

#[tokio::test]
async fn evidence_binds_absent_legacy_payload_still_passes() {
    use nemesis_board::IssueStatus;

    // binds 键缺席 = 旧形态 payload，诚实跳过不追溯（加法演进回归锁）。
    let payload = serde_json::json!({
        "node": "node-b",
        "delivery": {
            "commit": "cplegacycommit",
            "tree": "cplegacytree",
            "patch_truncated": false,
            "patch_path": "logs/deliveries/t-binds-legacy.patch",
            "checks": [
                {"tool": "exec", "cmd": "cargo test -p demo", "ok": true, "summary": "5 passed"}
            ]
        }
    });
    let (deps, _ws, issue_id) = evidence_gate_fixture(payload, "binds-legacy").await;
    let reviewed = review_issue(&deps, issue_id, ReviewCtx::first_stage())
        .await
        .expect("旧形态放行闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue_id).unwrap().status,
        IssueStatus::Done,
        "binds 缺席 = 旧形态照常放行（不追溯）"
    );
}

#[tokio::test]
async fn llm_parse_failure_unlimited_escalates_without_redispatch() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("llm-parsefail-unlimited");
    write_board_config(&deps.home, r#"{"unlimited_mode":true}"#);
    let issue = delivered_issue(&deps.store, "无限模式解析失败", "t-llm-parsefail-1");
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            // 恒乱码 → 解析失败 3 轮（非调用失败）→ 评审自身故障转人工。
            script: std::sync::Mutex::new(std::collections::VecDeque::new()),
            fallback: "不是 JSON 的评审输出".to_string(),
            on_call: None,
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("unlimited 解析失败按转人工闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "unlimited_mode 也不得因评审自身失败重派 worker（评审没出结论就没有重派授权）"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "评审自身失败 = 转人工：状态保持 in_review，不发车"
    );
    assert!(
        deps.store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("验收评审自身失败")
                && c.content.contains("连续 3 轮无法解析")),
        "必须落带失败原因的转人工评论"
    );
}

#[tokio::test]
async fn llm_need_evidence_selfcheck_dispatch_failure_falls_back() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("llm-selfcheck-fail");
    write_board_config(&deps.home, r#"{"review":{"selfcheck":true}}"#);
    let issue = delivered_issue(&deps.store, "取证派发失败兜底", "t-llm-b2b-1");
    // 空 RpcClient 无传输层 → call_with_timeout 必败 → 诚实兜底转人工。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: r#"{"verdict":"UNSURE","reasons":["证据不足"],"gap":"缺运行输出","need_evidence":true,"evidence_request":"请贴运行输出"}"#.to_string(),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("取证失败兜底闭环");
    assert!(reviewed);
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("取证派发失败")),
        "必须有取证派发失败评论: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // 兜底后按现有结论（UNSURE）转人工，不悬挂。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview
    );
    // 批 3 两层评论契约：事实评论 + 🎩 终局评论（ask 字样由终局承载）。
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("验收 agent 无法定案")),
        "取证失败必须落转人工事实评论"
    );
    assert!(
        comments.iter().any(|c| c.content.contains("请人工裁决")),
        "取证失败必须落终局裁决 ask（🎩 穷尽评论）"
    );
    assert!(
        !deps.selfcheck.has_inflight(issue.id),
        "派发失败不得注册在途自检"
    );
}

// AC 含 re: 交付文本锚点的单按需强制自检——全局
// board.review.selfcheck 关（默认）也触发；无锚点单维持默认关。
#[tokio::test]
async fn anchor_ac_forces_selfcheck_even_when_global_switch_off() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("f6-anchor-forced");
    // 不写 board config：review.selfcheck 默认关。
    // AC 带 [CHECK] re: 锚点，delivery 文本含 42 → 锚点过，进语义评审。
    let full = issue_in_review(
        &deps.store,
        "锚点单强制自检",
        "算式验证\n[CHECK] re:42",
        "## 结论\n交付完成：结果是 42",
    );
    seed_dispatch(&deps.store, "t-f6-anchor-1", full.id, "node-b");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: r#"{"verdict":"PASS","reasons":["锚点已过且结论明确"]}"#.to_string(),
        }),
    );

    let reviewed = review_issue(&deps, full.id, ReviewCtx::first_stage())
        .await
        .expect("F6 强制臂闭环");
    assert!(reviewed);
    let comments = deps.store.list_comments(full.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("取证派发失败")),
        "全局开关关时 re: 锚点单仍必须尝试自检取证（F6 强制臂）: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // 取证派发失败兜底：Err 臂落「⛔ 取证派发失败」后按原 verdict 处置
    // （PASS + auto_accept 缺省 true → done，不悬挂）。
    assert_eq!(
        deps.store.get_issue(full.id).unwrap().status,
        IssueStatus::Done
    );
    assert!(
        !deps.selfcheck.has_inflight(full.id),
        "派发失败不得注册在途自检"
    );

    // 对照：无 re: 锚点的 PASS 单，全局开关关 → 不尝试取证，PASS 正常处置。
    let plain = delivered_issue(&deps.store, "无锚点对照", "t-f6-plain-1");
    let reviewed2 = review_issue(&deps, plain.id, ReviewCtx::first_stage())
        .await
        .expect("对照单闭环");
    assert!(reviewed2);
    let plain_comments = deps.store.list_comments(plain.id).unwrap();
    assert!(
        !plain_comments.iter().any(|c| c.content.contains("取证")),
        "无锚点 + 全局关不得触发自检: {:?}",
        plain_comments
            .iter()
            .map(|c| &c.content)
            .collect::<Vec<_>>()
    );
    assert!(!deps.selfcheck.has_inflight(plain.id));
}

// ===== 降级交付游标不得被验收流程评论抢走（子单 22）=====
// worker 非结构化交付走 write_back 降级臂落 Comment 形态；自检挂起评论
//（author=评审节点，同为 agent+Comment 形态）晚于交付写入时，二段验收的
// worker_report 游标曾被它抢走 → 锚点对「⏳ 验收暂缓…」文本判定必 FAIL，
// 重派/换节点均不可自愈（三连败转人工）。修复：fallback 限定作者 = 最新
// 派发行 worker_id（write_back 落库与派发行逐字同源）。
#[tokio::test]
async fn degraded_delivery_cursor_survives_review_meta_comments() {
    use nemesis_board::{Actor, CommentType, IssueStatus, NewComment, NewIssue};

    let (deps, _ws) = review_deps("degraded-cursor-meta");
    let issue = deps
        .store
        .create_issue(NewIssue {
            title: "降级交付游标回归".to_string(),
            description: String::new(),
            priority: 2,
            acceptance_criteria: Some("算式验证\n[CHECK] re:42".to_string()),
            creator: Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    let reviewer = Actor::agent("node-a");
    deps.store
        .transition_issue(issue.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    // 降级交付：write_back 无格式臂形态（ctype=Comment + 汇报前缀），
    // 作者 = 派发执行者 node-b（与派发行 worker_id 逐字同源）。
    deps.store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: Actor::agent("node-b"),
            content: "✅ worker 汇报完成：\n\n结果是 42".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    seed_dispatch(&deps.store, "t-degraded-cursor-1", issue.id, "node-b");
    // 验收流程评论晚于交付写入（= 挂起后的二段验收现场），走真实出口。
    post_review_comment(
        &deps.store,
        issue.id,
        deps.identity.node_id(),
        "⏳ 验收暂缓（board.review.selfcheck）：评审 agent 需要更多证据（测试模拟 NB-21 现场文本）",
    )
    .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: r#"{"verdict":"PASS","reasons":["锚点已过且结论明确"]}"#.to_string(),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("二段评审闭环");
    assert!(reviewed);
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("客观锚点检查通过")),
        "worker_report 游标必须保持 worker 交付（锚点对「结果是 42」判定）: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("逐条差距")),
        "验收流程评论不得冒充 worker 汇报抢游标: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn llm_experience_note_distilled_into_team_memory() {
    let (deps, _ws) = review_deps("llm-experience");
    write_board_config(&deps.home, r#"{"auto_accept":true}"#);
    let issue = delivered_issue(&deps.store, "经验蒸馏", "t-llm-exp-1");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: r#"{"verdict":"PASS","reasons":["对照成立"],"gap":"","experience":{"category":"调试","scope":"rust","content":"先看日志再改码"}}"#.to_string(),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("带经验槽位的评审闭环");
    assert!(reviewed);
    let mem = deps.store.list_team_memory(None, true).expect("查经验库");
    assert!(
        mem.iter()
            .any(|m| m.category == "调试" && m.content.contains("先看日志再改码")),
        "评审经验必须经 store_experience 入 team_memory: {:?}",
        mem.iter().map(|m| &m.category).collect::<Vec<_>>()
    );
}

// ===== review_parent_issue LLM 语义臂（PASS 收口 / FAIL 转人工 / 解析失败） =====

#[tokio::test]
async fn parent_llm_pass_auto_closes_and_settles() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("parent-llm-pass");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(&deps.store, "父单语义收口", "", "（父单验收输入=子单汇总）");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("父单 PASS 闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::Done,
        "父单 PASS + auto_close_parent 必须落 done"
    );
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_auto_close")
    );
    assert!(
        deps.store
            .list_comments(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("父单收口验收通过")),
        "必须落自动收口评论"
    );
}

/// LLM 返回前顺手拉起 estop——模拟「评审 LLM 长跑期间挂急停」（发起时
/// 未生效、结束时已挂起）。供 post-LLM 检查点（EST-03）回归锁直驱。
struct EstopMidLlm {
    reply: String,
    estop: Arc<nemesis_agent::estop::EstopState>,
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::LlmProvider for EstopMidLlm {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        _options: Option<nemesis_agent::types::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
        self.estop.trigger();
        Ok(nemesis_agent::r#loop::LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: self.reply.clone(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

#[tokio::test]
async fn parent_llm_pass_estop_mid_review_parks_not_closes() {
    // EST-03 父单收口 PASS 臂回归锁：收口评审 LLM 长跑期间挂急停
    // ——发起时未生效（入口①过）、结束时已挂起，PASS 臂落 done +
    // on_issue_settled 级联前必须复查停车，不越过急停继续自动收口。
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("parent-llm-estop-mid");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(&deps.store, "父单收口急停", "", "（父单验收输入=子单汇总）");
    attach_loop(
        &deps,
        Arc::new(EstopMidLlm {
            reply: review_json("PASS", ""),
            estop: deps.estop.clone(),
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("父单收口闭环");
    assert!(!reviewed, "estop 中途挂起必须停车返回未评审");
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview,
        "急停中途挂起不得落 done"
    );
    let parked = deps.estop_parked.lock().unwrap().clone();
    assert!(
        parked.contains(&(ParkedKind::Parent, parent.id)),
        "PASS 臂检查点必须按 (Parent, id) 停车入队: {parked:?}"
    );
    assert!(
        !deps
            .store
            .list_comments(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("父单收口验收通过")),
        "急停中途挂起不得落自动收口评论"
    );
}

#[tokio::test]
async fn parent_llm_fail_escalates_with_gap_comment() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("parent-llm-fail");
    // parent_remediation_max=0（关自动返工）= 本测钉「FAIL → 转人工」旧行为；
    // 默认开（2 轮）下的 FAIL 承接见 parent_llm_fail_auto_remediates_via_rework_child。
    write_board_config(
        &deps.home,
        r#"{"auto_close_parent":true,"review":{"parent_remediation_max":0}}"#,
    );
    let parent = issue_in_review(&deps.store, "父单语义未过", "", "（父单验收输入=子单汇总）");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "子单结论互相矛盾"),
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("父单 FAIL 闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview,
        "父单 FAIL 转人工保持 in_review"
    );
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_escalate_human")
    );
    let comments = deps.store.list_comments(parent.id).unwrap();
    let esc = comments
        .iter()
        .find(|c| c.content.contains("父单收口验收未定案（FAIL）"))
        .expect("必须落父单转人工评论");
    assert!(
        esc.content.contains("差距：") && esc.content.contains("子单结论互相矛盾"),
        "父单 FAIL 评论必须带差距: {}",
        esc.content
    );
    assert!(
        esc.content.contains("自动返工未开启"),
        "承接被拒（配置关）必须在转人工评论注记原因: {}",
        esc.content
    );
    assert!(
        !deps
            .store
            .list_children(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.title.starts_with("返工：")),
        "配置关闭时不得创建返工子单"
    );
}

/// 父单收口 FAIL 自动返工承接（「FAIL 弹回人工」根修）：
/// 差距具体（gap 非空）+ 默认配置（parent_remediation_max=2）→ 自动创建
/// 「返工：」子单（挂父单名下、差距原文进描述、继承项目/职能），父单保持
/// in_review 不弹人工，决策词 parent_auto_remediate，评论带返工单号与差距。
#[tokio::test]
async fn parent_llm_fail_auto_remediates_via_rework_child() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("parent-llm-remediate");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(
        &deps.store,
        "父单语义未过待返工",
        "",
        "（父单验收输入=子单汇总）",
    );
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "黑盒用例存在失败与阻塞未闭合"),
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("父单 FAIL 承接闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview,
        "承接成功后父单保持 in_review（不转人工）"
    );
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_auto_remediate"),
        "承接路径决策词 = parent_auto_remediate"
    );
    let children = deps.store.list_children(parent.id).unwrap();
    let rem = children
        .iter()
        .find(|c| c.title.starts_with("返工："))
        .expect("必须自动创建返工子单");
    assert!(
        rem.title.contains("第 1/2 轮"),
        "返工单标题带轮次: {}",
        rem.title
    );
    assert!(
        rem.description.contains("黑盒用例存在失败与阻塞未闭合"),
        "差距原文必须进返工单描述: {}",
        rem.description
    );
    assert_eq!(
        rem.acceptance_criteria.as_deref(),
        Some(format!(
            "- 父单 {} 收口评审差距逐条闭合（差距清单见任务描述），每条附验证证据\n- 交付评论逐条列出：差距 → 修复动作 → 验证结果，不得有未闭合残留",
            parent.number
        ))
        .as_deref(),
        "返工单 AC = 差距闭合判据"
    );
    let comments = deps.store.list_comments(parent.id).unwrap();
    let note = comments
        .iter()
        .find(|c| c.content.contains("已自动创建返工子单"))
        .expect("必须落承接评论");
    assert!(
        note.content.contains(&rem.number) && note.content.contains("黑盒用例存在失败与阻塞未闭合"),
        "承接评论必须带返工单号与差距: {}",
        note.content
    );
}

/// 返工轮数预算（parent_remediation_max=2）：已有 2 个「返工：」子单（按
/// 尝试计轮，含 cancelled）→ 再 FAIL 不建第三单，落既有转人工（评论注记
/// 预算用满）。
#[tokio::test]
async fn parent_llm_fail_remediation_cap_exhausted_escalates() {
    use nemesis_board::NewIssue;
    let (deps, _ws) = review_deps("parent-llm-remediate-cap");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(
        &deps.store,
        "父单返工预算耗尽",
        "",
        "（父单验收输入=子单汇总）",
    );
    for round in 1..=2 {
        deps.store
            .create_issue(NewIssue {
                title: format!("返工：父单返工预算耗尽（第 {round}/2 轮）"),
                description: "历史返工单".to_string(),
                priority: 2,
                creator: nemesis_board::Actor::system("board-review"),
                parent_issue_id: Some(parent.id),
                ..Default::default()
            })
            .unwrap();
    }
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "仍有差距"),
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("预算耗尽 FAIL 闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.list_children(parent.id).unwrap().len(),
        2,
        "预算用满不得再建返工子单"
    );
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_escalate_human"),
        "预算用满落既有转人工"
    );
    assert!(
        deps.store
            .list_comments(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("父单收口验收未定案（FAIL）")
                && c.content.contains("自动返工已用满轮数预算（2 轮）")),
        "转人工评论必须注记预算用满"
    );
}

#[tokio::test]
async fn parent_llm_parse_failure_posts_honest_comment() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("parent-llm-parsefail");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(&deps.store, "父单评审失败", "", "（父单验收输入=子单汇总）");
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([Err(
                "上游超时".to_string()
            )])),
            fallback: String::new(),
            on_call: None,
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("父单评审失败诚实闭环");
    assert!(reviewed);
    // S 类挂起：评审侧故障持态（in_review 保持），恢复全自动（启动重放 /
    // review.retrigger），牌永不亮。
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview,
        "评审侧故障不惩罚交付：父单保持 in_review 挂起"
    );
    assert!(
        deps.store
            .list_comments(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("父单收口挂起自动处理")
                && c.content.contains("上游超时")
                && c.content.contains("review.retrigger")),
        "必须落带失败原因的父单收口挂起评论"
    );
}

/// review_issue 父单分流——review.retrigger 对收口
/// 失败转人工（保持 in_review）的父单一键重评时，review_issue 必须识别
/// 「有子单」并分流 review_parent_issue（收口汇总语义），不得跑子单式
/// 评审（父单自身无交付汇报，跑出来的是无依据结论；PASS 臂还会错误
/// auto-done 父单绕过收口评审）。分流证据 = 决策词走 parent_escalate_human
/// （子单式评审 FAIL 无派发记录不会产出该决策词）。parent_remediation_max=0
/// （本测钉路由语义，不测承接——默认开时承接见 parent_llm_fail_auto_）。
#[tokio::test]
async fn review_issue_diverts_parent_with_children_to_parent_review() {
    use nemesis_board::{IssueStatus, NewIssue};
    let (deps, _ws) = review_deps("divert-parent");
    write_board_config(
        &deps.home,
        r#"{"auto_close_parent":true,"review":{"parent_remediation_max":0}}"#,
    );
    let parent = issue_in_review(
        &deps.store,
        "父单分流",
        "",
        "（父单不该被当成 worker 交付评审——本 Delivery 是干扰项）",
    );
    deps.store
        .create_issue(NewIssue {
            title: "子单占位".to_string(),
            priority: 2,
            creator: nemesis_board::Actor::agent("node-a"),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "子单结论缺口"),
        }),
    );

    let reviewed = review_issue(&deps, parent.id, ReviewCtx::first_stage())
        .await
        .expect("父单分流评审必须闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview,
        "父单 FAIL 转人工保持 in_review"
    );
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_escalate_human"),
        "必须走父单收口语义（parent_escalate_human），证明分流生效"
    );
    assert!(
        deps.store
            .list_comments(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("父单收口验收未定案（FAIL）")),
        "必须落父单收口转人工评论（非子单式评审产物）"
    );
}

// =====：评审自身失败自动重评（failure_retries） =====

/// handoff JSON 读取助手（断言在场 + 反序列化）。
fn read_handoff_json(ws: &std::path::Path, number: &str) -> serde_json::Value {
    let path = nemesis_board::handoff::handoff_path(ws, number);
    assert!(path.is_file(), "停车档案必须落盘：{}", path.display());
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).expect("handoff JSON")
}

#[tokio::test]
async fn ua_unsure_park_writes_handoff_archive() {
    use nemesis_board::IssueStatus;
    let (deps, ws) = review_deps("ua-unsure");
    let issue = delivered_issue(&deps.store, "UNSURE 停车档案", "t-ua-unsure-1");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("UNSURE", "证据不足"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("UNSURE 闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview
    );

    let doc = read_handoff_json(&ws, &issue.number);
    assert_eq!(doc["schema"], 1);
    assert_eq!(doc["issue"], issue.number.as_str());
    // 单轮 UNSURE 走 EscalateHuman 通用臂：诚实分型 unsure（≠ streak 闸的
    // unsure_streak——默认阈值 2，一轮不构成 streak）。
    assert_eq!(doc["stop_kind"], "unsure");
    assert_eq!(doc["suggested_action"], "manual_check");
    assert!(
        doc["resume_entry"]
            .as_str()
            .unwrap()
            .contains("review.retrigger"),
        "resume 入口必须可执行: {}",
        doc["resume_entry"]
    );
    // 停车评论带档案注记（人可读轨指路机器可读轨）。
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("停车现场已存档")),
        "转人工评论必须带停车档案注记"
    );
}

#[tokio::test]
async fn ua_budget_park_writes_handoff_archive() {
    use nemesis_board::IssueStatus;
    let (deps, ws) = review_deps("ua-budget");
    write_board_config(&deps.home, r#"{"max_redispatch":0}"#);
    let issue = delivered_issue(&deps.store, "预算停车档案", "t-ua-budget-1");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "缺口乙"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("FAIL+零预算闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview
    );

    let doc = read_handoff_json(&ws, &issue.number);
    // max_redispatch=0 的 FAIL 走 EscalateHuman 通用臂：诚实分型
    // redispatch_budget（≠ token 会话预算的 budget）。
    assert_eq!(doc["stop_kind"], "redispatch_budget");
    assert_eq!(doc["suggested_action"], "manual_check");
    assert!(
        doc["environment"].as_object().is_some(),
        "environment 快照必须在场: {}",
        doc["environment"]
    );
}

#[tokio::test]
async fn ua_defect_gate_park_writes_handoff_archive() {
    use nemesis_board::{CommentType, IssueStatus, NewComment, NewIssue};

    let (deps, ws) = review_deps("ua-defect-gate");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_close_parent":true}}"#,
    )
    .unwrap();
    // 总监穷尽适配（停车出口接总监批3）：判不可达成 → 停车档案断言语义对齐。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", ""),
        }),
    );
    let creator = nemesis_board::Actor::agent("node-a");
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "UA 缺陷父单".to_string(),
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let child = deps
        .store
        .create_issue(NewIssue {
            title: "UA 缺陷子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InReview, &creator)
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: child.id,
            author: nemesis_board::Actor::agent("node-w"),
            content: "完成\n[P1] 内存泄漏未修".to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(reviewed);

    let doc = read_handoff_json(&ws, &parent.number);
    assert_eq!(doc["stop_kind"], "defect_gate");
    assert_eq!(doc["suggested_action"], "manual_check");
    assert_eq!(doc["environment"]["unclosed_defects"], 1);
}

/// 决策面共用：in_review 单 + 恒失败 LLM。
fn n2_fail_fixture(deps: &BoardReviewDeps, name: &str) -> nemesis_board::Issue {
    let issue = issue_in_review(&deps.store, name, "", "## 结论\n交付完成");
    attach_loop(
        deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([Err(
                "LLM 调用失败：连接被重置".to_string(),
            )])),
            fallback: String::new(),
            on_call: None,
        }),
    );
    issue
}

/// 预算内（failure_retries=1，ctx.retry=0）→ 落「自动重评」审计评论，
/// 不落「请人工裁决」（重评 spawn 的 60s 延迟任务随测试 runtime 结束取消）。
#[tokio::test]
async fn n2_review_failure_within_budget_schedules_retry() {
    let (deps, _ws) = review_deps("n2-retry");
    write_board_config(&deps.home, r#"{"review":{"failure_retries":1}}"#);
    let issue = n2_fail_fixture(&deps, "评审失败重评");

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("重评调度闭环");
    assert!(reviewed);
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("自动重评（第 1/1 次）")),
        "必须落自动重评审计评论：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("请人工裁决")),
        "预算内不得直接转人工"
    );
}

/// failure_retries=0（关）→ S 类挂起：不转人工不等人（评审侧故障持态，
/// 恢复全自动），落挂起评论。
#[tokio::test]
async fn n2_review_failure_retries_zero_suspends_selfheal() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("n2-off");
    write_board_config(&deps.home, r#"{"review":{"failure_retries":0}}"#);
    let issue = n2_fail_fixture(&deps, "评审失败挂起");

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("挂起闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "评审侧故障不惩罚交付：单据保持 in_review 挂起"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("验收评审自身失败")
                && c.content.contains("已挂起自动验收")
                && c.content.contains("review.retrigger")),
        "0=关必须落 S 类挂起评论（不等人）"
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("自动重评")),
        "0=关不得调度重评"
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("请人工裁决")),
        "S 类挂起不等人：不得转人工"
    );
}

/// 重评轮再失败（ctx.retry 已达预算）→ S 类挂起（预算耗尽），不再调度。
#[tokio::test]
async fn n2_review_failure_budget_exhausted_suspends_selfheal() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("n2-exhausted");
    write_board_config(&deps.home, r#"{"review":{"failure_retries":1}}"#);
    let issue = n2_fail_fixture(&deps, "重评预算耗尽");

    let ctx = ReviewCtx {
        allow_selfcheck: true,
        evidence: None,
        retry: 1,
        exec_session_key: None,
    };
    let reviewed = review_issue(&deps, issue.id, ctx).await.expect("闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "预算耗尽挂起：单据保持 in_review（不等人）"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("验收评审自身失败")
                && c.content.contains("已挂起自动验收")
                && c.content.contains("review.retrigger")),
        "预算耗尽必须落 S 类挂起评论"
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("自动重评")),
        "预算耗尽不得再调度重评"
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("请人工裁决")),
        "S 类挂起不等人：不得转人工"
    );
}

// ===== review_project_completion LLM 语义臂（PASS 收口 / 解析失败全父单评论） =====

fn done_top_parent(deps: &BoardReviewDeps, pid: i64, title: &str) -> nemesis_board::Issue {
    use nemesis_board::{IssueStatus, NewIssue};
    let creator = nemesis_board::Actor::agent("node-a");
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: title.to_string(),
            creator: creator.clone(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::Done, &creator)
        .unwrap();
    parent
}

#[tokio::test]
async fn project_llm_pass_completes_and_records_per_parent() {
    let (deps, _ws) = review_deps("project-llm-pass");
    write_board_config(&deps.home, r#"{"review":{"auto_close_project":true}}"#);
    let pid = deps
        .store
        .create_project(
            "语义收口项目",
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
    let parent = done_top_parent(&deps, pid, "语义收口父单");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_project_completion(&deps, pid)
        .await
        .expect("项目 PASS 闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_project(pid).unwrap().status,
        "completed",
        "项目 PASS 必须落 completed"
    );
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("project_complete"),
        "项目级结论记在各顶层父单名下"
    );
}

/// 挂点⑧接管回归锁（真机 run 6 实录）：requirement-dev 自动验收 PASS 时
/// 流程接管（挂 DeliveryAccept 强人工卡），引擎**不得**直收——completed/
/// 挂点⑦（phase=completed）/closed（伞单自动完成 + 三件套）全部等人工
/// 验收通过；结论审计照常落（决策与收口分离）。
#[tokio::test]
async fn reqdev_auto_pass_takeover_hangs_card_not_complete() {
    let (deps, _ws) = review_deps("reqdev-takeover-pass");
    write_board_config(&deps.home, r#"{"review":{"auto_close_project":true}}"#);
    let pid = deps
        .store
        .create_project(
            "双层验收接管项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap()
        .id;
    let parent = done_top_parent(&deps, pid, "接管项目父单");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_project_completion(&deps, pid)
        .await
        .expect("项目 PASS 闭环");
    assert!(reviewed);
    let project = deps.store.get_project(pid).unwrap();
    assert_ne!(
        project.status, "completed",
        "接管态引擎不得直收 completed（人工完整验收卡在挂）"
    );
    assert_ne!(
        project.phase,
        nemesis_board::models::ProjectPhase::Completed.as_str(),
        "接管态流程不得置 phase=completed（等人工验收通过的挂点⑦）"
    );
    let pending: Vec<_> = deps
        .store
        .list_touchpoints_by_status(nemesis_board::models::TouchpointStatus::Pending)
        .unwrap()
        .into_iter()
        .filter(|tp| tp.kind == nemesis_board::models::TouchpointKind::DeliveryAccept)
        .collect();
    assert_eq!(
        pending.len(),
        1,
        "PASS 接管必须恰好挂一张 DeliveryAccept 强人工验收卡"
    );
    let carrier = deps.store.get_issue(pending[0].issue_id).unwrap();
    assert_ne!(
        carrier.status,
        nemesis_board::IssueStatus::Done,
        "验收载体单在人工确认前不得 done"
    );
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("project_complete"),
        "PASS 决策审计照常落（决策与收口分离）"
    );
}

#[tokio::test]
async fn project_llm_parse_failure_comments_all_parents() {
    let (deps, _ws) = review_deps("project-llm-parsefail");
    write_board_config(&deps.home, r#"{"review":{"auto_close_project":true}}"#);
    let pid = deps
        .store
        .create_project(
            "评审失败项目",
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
    let p1 = done_top_parent(&deps, pid, "失败项目父单A");
    let p2 = done_top_parent(&deps, pid, "失败项目父单B");
    attach_loop(
        &deps,
        Arc::new(ScriptedLlm {
            script: std::sync::Mutex::new(std::collections::VecDeque::from([Err(
                "全部检查员失联".to_string(),
            )])),
            fallback: String::new(),
            on_call: None,
        }),
    );

    let reviewed = review_project_completion(&deps, pid)
        .await
        .expect("项目评审失败诚实闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_project(pid).unwrap().status,
        "active",
        "评审侧故障不惩罚交付：项目状态不动（挂起）"
    );
    for p in [p1.id, p2.id] {
        assert!(
            deps.store.list_comments(p).unwrap().iter().any(|c| c
                .content
                .contains("项目「评审失败项目」收口挂起自动处理")
                && c.content.contains("全部检查员失联")
                && c.content.contains("review.retrigger")),
            "每个顶层父单都必须收到项目收口挂起评论（issue {p}）"
        );
    }
}

// ===== replay_stuck_reviews 扫描主链（estop 停车作观测面） =====

#[tokio::test]
async fn replay_stuck_reviews_replays_all_three_kinds() {
    use nemesis_board::{IssueStatus, NewIssue};
    let (deps, _ws) = review_deps("replay-all-kinds");

    // ③ 项目先行建（project 表 id=1；与 issue 表 id 独立编号，须保证停车
    // 队列里 (kind,id) 三元组 id 互不碰撞才能逐一断言）。
    let pid = deps
        .store
        .create_project(
            "重放项目",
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
    let _parent_done_id = done_top_parent(&deps, pid, "重放项目父单").id;

    // 占位 issue（id=1，backlog 不参与重放），保证后续 id 与 project 错开。
    deps.store
        .create_issue(NewIssue {
            title: "占位".to_string(),
            creator: nemesis_board::Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();

    // ① 叶子：in_review + 已交付（writeback 发生过）+ 从未评审。
    let leaf = delivered_issue(&deps.store, "重放叶子", "t-replay-leaf");

    // ② 父单：in_review + 全子单 done + 从未收口。
    let parent = issue_in_review(&deps.store, "重放父单", "", "（父单验收输入=子单汇总）");
    let creator = nemesis_board::Actor::agent("node-a");
    let child = deps
        .store
        .create_issue(NewIssue {
            title: "重放子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(child.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(child.id, IssueStatus::Done, &creator)
        .unwrap();

    deps.estop.trigger();
    replay_stuck_reviews(&deps, &[]);
    // spawn 是 fire-and-forget：等停车登记落地。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if deps.estop_parked.lock().unwrap().len() == 3 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let parked = deps.estop_parked.lock().unwrap().clone();
    assert!(
        parked.contains(&(ParkedKind::Issue, leaf.id)),
        "叶子必须按 Issue 维度重放: {parked:?}"
    );
    assert!(
        parked.contains(&(ParkedKind::Parent, parent.id)),
        "全 done 父单必须按 Parent 维度重放: {parked:?}"
    );
    assert!(
        parked.contains(&(ParkedKind::Project, pid)),
        "全 done 项目必须按 Project 维度重放: {parked:?}"
    );
    for (kind, id) in &parked {
        if matches!(kind, ParkedKind::Project) {
            continue; // 项目维度停的是 project_id，无评论表
        }
        assert!(
            deps.store
                .list_comments(*id)
                .unwrap()
                .iter()
                .any(|c| c.content.contains("estop 急停中")),
            "重放条目 {id} 必须被 estop 保险丝拦下留痕"
        );
    }

    // skip 传刚唤醒条目：同态重扫不得双发（去重闸）。
    replay_stuck_reviews(
        &deps,
        &[
            (ParkedKind::Issue, leaf.id),
            (ParkedKind::Parent, parent.id),
            (ParkedKind::Project, pid),
        ],
    );
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        deps.estop_parked.lock().unwrap().len(),
        3,
        "skip 列表内的条目不得二次重放"
    );
}

#[tokio::test]
async fn replay_stuck_reviews_skips_concluded_and_undelivered() {
    let (deps, _ws) = review_deps("replay-guards");

    // 无 Delivery 的纯看板 in_review 单：不扫（人工挪入不自动验收）。
    let manual = issue_in_review_as(
        &deps.store,
        "人工挪入无交付",
        nemesis_board::Actor::agent("node-a"),
    );

    // 已有结论的叶子：sticky 不重放。
    let concluded = delivered_issue(&deps.store, "已有结论叶子", "t-replay-done");
    record_auto_decide(
        &deps,
        concluded.id,
        "suggest_manual",
        "PASS",
        serde_json::json!({ "reasons": "历史结论" }),
    );

    deps.estop.trigger();
    replay_stuck_reviews(&deps, &[]);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let parked = deps.estop_parked.lock().unwrap().clone();
    assert!(
        !parked.iter().any(|&(_, id)| id == manual.id),
        "无交付叶子不得重放: {parked:?}"
    );
    assert!(
        !parked.iter().any(|&(_, id)| id == concluded.id),
        "已有结论的单据 sticky 不重放: {parked:?}"
    );
    assert!(
        deps.store
            .list_comments(manual.id)
            .unwrap()
            .iter()
            .all(|c| !c.content.contains("estop 急停中")),
        "无交付叶子不应被 spawn"
    );
}

/// 4a（17 场景观察点⑥根修）回归锁：writeback 评论三形态中，
/// 降级 ✅ Comment（parse_delivery_report 不中的无格式写回）与失败 ⛔
/// Comment（error 回调）形态的 in_review 单同样必须被重放——修复前
/// delivered 闸只认 Delivery，这两类单重启后永久卡死无自愈。
#[tokio::test]
async fn replay_stuck_reviews_covers_degraded_and_failed_writebacks() {
    use nemesis_board::{Actor, CommentType, NewComment};
    let (deps, _ws) = review_deps("replay-degraded-failed");

    // 降级形态：dispatch done + ✅ Comment（无 Delivery——write_back 对
    // 无结构化格式汇报的诚实降级写回形态）。
    let degraded = issue_in_review_as(&deps.store, "降级写回叶子", Actor::agent("node-a"));
    seed_dispatch(&deps.store, "t-replay-degraded", degraded.id, "node-b");
    deps.store
        .add_comment(NewComment {
            issue_id: degraded.id,
            author: Actor::agent("node-b"),
            content: "✅ worker 汇报完成：\n\n文本无结构化格式".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();

    // 失败形态：dispatch failed + ⛔ Comment（error 回调同样转 in_review
    // 进验收决策链——board_dispatch.rs 写回注释明示）。
    let failed = issue_in_review_as(&deps.store, "失败写回叶子", Actor::agent("node-a"));
    deps.store
        .insert_dispatch(
            "t-replay-failed",
            failed.id,
            "node-b",
            &Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch(
            "t-replay-failed",
            nemesis_board::models::dispatch_state::FAILED,
        )
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: failed.id,
            author: Actor::agent("node-b"),
            content: "⛔ worker 汇报失败：\n\nboom".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();

    deps.estop.trigger();
    replay_stuck_reviews(&deps, &[]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if deps.estop_parked.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let parked = deps.estop_parked.lock().unwrap().clone();
    assert!(
        parked.contains(&(ParkedKind::Issue, degraded.id)),
        "降级写回叶子（dispatch done + ✅ Comment 无 Delivery）必须重放: {parked:?}"
    );
    assert!(
        parked.contains(&(ParkedKind::Issue, failed.id)),
        "失败写回叶子（dispatch failed + ⛔ Comment）必须重放: {parked:?}"
    );
}

/// 重放扫描父单臂实单过滤（NB-31 误发车根修回归锁）：子树全是辅助单
/// （REQ_DRAFT 起草单等）的 in_review 父单**不得**触发通用收口验收重放
/// ——NB-23 实录：requirement-dev 进度单等人工 plan_confirm 时被重放
/// 扫描用「系统自动生成」的通用验收标准评出元级假差距 → 误开返工单
/// NB-31。镜像 sync_one_parent 的实单过滤语义：辅助子树 = 流程单非收口
/// 载体，零动作；对照臂（真实 done 子树）照常重放，防过滤过狠。
#[tokio::test]
async fn replay_parent_arm_skips_auxiliary_only_subtree() {
    use nemesis_board::{Actor, IssueStatus, NewIssue, REQ_DRAFT_ORIGIN_TYPE, TaskOrigin};
    let (deps, _ws) = review_deps("replay-aux-parent");

    let creator = Actor::agent("node-a");
    // 辅助子树父单（进度单形态）：in_review + 唯一子单 = REQ_DRAFT 起草单
    // 且已 done。
    let aux_parent = issue_in_review(
        &deps.store,
        "需求方案进度单",
        "",
        "（流程载体，等人工确认）",
    );
    let aux_child = deps
        .store
        .create_issue(NewIssue {
            title: "方案起草单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(aux_parent.id),
            origin: Some(TaskOrigin {
                origin_type: REQ_DRAFT_ORIGIN_TYPE.to_string(),
                origin_id: "draft-1".to_string(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(aux_child.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(aux_child.id, IssueStatus::Done, &creator)
        .unwrap();

    // 对照臂：真实 done 子树父单（业务拆解形态）——照常重放。
    let real_parent = issue_in_review(&deps.store, "业务父单", "", "（父单验收输入=子单汇总）");
    let real_child = deps
        .store
        .create_issue(NewIssue {
            title: "业务子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(real_parent.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(real_child.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(real_child.id, IssueStatus::Done, &creator)
        .unwrap();

    deps.estop.trigger();
    replay_stuck_reviews(&deps, &[]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if !deps.estop_parked.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let parked = deps.estop_parked.lock().unwrap().clone();
    assert!(
        !parked.contains(&(ParkedKind::Parent, aux_parent.id)),
        "辅助子树父单不得触发收口重放（等的是人工触点不是机器验收）: {parked:?}"
    );
    assert!(
        parked.contains(&(ParkedKind::Parent, real_parent.id)),
        "真实 done 子树父单照常重放（过滤不得过狠）: {parked:?}"
    );
}

/// review_parent_issue 入口 pending 触点闸（NB-31 纵深防御第二层回归锁）：
/// 父单挂 pending 人工触点（plan_confirm 强人工卡）时自动收口让位——
/// 任何触发路径（重放/钩子/retrigger）进本函数都被此闸覆盖。触点裁决
/// （confirm）后闸自然放行。
#[tokio::test]
async fn parent_review_yields_to_pending_touchpoint() {
    use nemesis_board::{NewTouchpoint, TouchpointKind};
    let (deps, _ws) = review_deps("parent-tp-gate");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(&deps.store, "等人工确认的进度单", "", "（流程载体）");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );
    deps.store
        .create_touchpoint(&NewTouchpoint {
            issue_id: parent.id,
            project_id: None,
            kind: TouchpointKind::PlanConfirm,
            deadline_ms: 0,
            payload: r#"{"summary":"方案摘要"}"#.to_string(),
        })
        .unwrap();

    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(
        !reviewed,
        "pending 触点在场时自动收口必须让位（Ok(false) 跳过）"
    );
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        nemesis_board::IssueStatus::InReview,
        "单据保持 in_review 等人工裁决触点"
    );
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        None,
        "让位不落任何审计结论"
    );
}

// ===== spawn_selfcheck_second_stage：error 回报诚实转人工 =====

#[tokio::test]
async fn selfcheck_second_stage_error_escalates_honestly() {
    let (deps, _ws) = review_deps("b2b-error");
    let issue = delivered_issue(&deps.store, "取证回报失败", "t-b2b-err-1");

    spawn_selfcheck_second_stage(
        deps.clone(),
        issue.id,
        "error".to_string(),
        "worker 内部崩溃".to_string(),
        None,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let found = deps
            .store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("自检取证挂起自动处理"));
        if found || std::time::Instant::now() > deadline {
            assert!(found, "error 回报必须落取证挂起评论（不等人）");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // S 类挂起：评审保持 in_review（自动重入），未发生重派。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        nemesis_board::IssueStatus::InReview
    );
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 1);
}

#[tokio::test]
async fn selfcheck_suspension_comment_never_serves_as_worker_report() {
    use nemesis_board::{CommentType, IssueStatus};
    // Extended Tests /T-MRG in_review 停车根因回归锁：锚
    // 点强制自检在二段评审前挂「⏳ 验收暂缓」（评审者自己 agent 署名），
    // 二段的交付回退（无结构化 Delivery → 最近 agent 评论）此前抓到这张
    // 比 worker 汇报更新的自述评论 → re: 交付文本锚点必假红 → FAIL → 重
    // 派循环 → 预算耗尽转人工。回退必须排除评审者自己，落在真实 worker
    // 汇报上。
    let (deps, _ws) = review_deps("selfcheck-poison");
    let reviewer = nemesis_board::Actor::agent("node-a"); // = deps.cluster.node_id()
    let issue = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "自检暂缓评论不充作 worker 汇报".into(),
            priority: 2,
            acceptance_criteria: Some("[CHECK] re:FILE_EDIT_DONE".into()),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    // 事故现场：worker 非结构化汇报 = 诚实降级的普通评论（不走 Delivery
    // 主通道，才进回退路径）。
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "FILE_EDIT_DONE 已按任务要求完成文件编辑".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    // 复现生产时序：自检派发成功后、二段评审前，评审者先挂暂缓评论
    // （review_issue 原文形态，agent 署名=评审者自己，比 worker 汇报新）。
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: reviewer,
            content: "⏳ 验收暂缓（board.review.selfcheck）：评审 agent 需要更多证据，已向执行 worker 发起取证（task t-poison-1）。\n\n取证请求：请回报证据\n\nworker 回报后自动进行二段验收。".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    // 一条已完结派发：锚点强制臂要求非空 dispatches；终态免重复派发闸。
    seed_dispatch(&deps.store, "t-poison-1", issue.id, "node-b");

    let provider = Arc::new(CapturingLlm {
        director_reply: None,
        negotiation_reply: None,
        prompts: std::sync::Mutex::new(Vec::new()),
        reply: review_json("PASS", ""),
    });
    attach_loop(&deps, provider.clone());
    write_board_config(&deps.home, r#"{"auto_accept":true}"#);

    // 二段评审（取证回报 ok + 证据注入；与 cluster_init 自检回调同参形态）。
    spawn_selfcheck_second_stage(
        deps.clone(),
        issue.id,
        "ok".to_string(),
        "取证回报：文件已实际写入".to_string(),
        None,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if deps.store.get_issue(issue.id).unwrap().status == IssueStatus::Done
            || std::time::Instant::now() > deadline
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Done,
        "worker 汇报命中 re: 锚点 + PASS + auto_accept → done（回退抓错评论则 FAIL 停车）"
    );
    let prompts = provider.prompts.lock().unwrap().join("\n");
    // 暂缓评论合法保留在讨论线程段（上一轮评审意见在场是设计语义）——
    // 负断言只对「worker 汇报」槽，不对全 prompt。
    let report_slot = prompts
        .split("## worker 汇报")
        .nth(1)
        .expect("prompt 必含 worker 汇报段")
        .split("\n## ")
        .next()
        .expect("报告段非空")
        .to_string();
    assert!(
        report_slot.contains("FILE_EDIT_DONE 已按任务要求完成文件编辑"),
        "二段评审的报告槽必须是 worker 汇报: {report_slot}"
    );
    assert!(
        !report_slot.contains("验收暂缓"),
        "评审者自己的暂缓评论不得充作报告槽: {report_slot}"
    );
}

// ===== run_project_summary 成功路径（AI 生成件落盘） =====

#[tokio::test]
async fn run_project_summary_success_writes_summary_doc() {
    let (deps, _ws) = review_deps("summary-success");
    // 档案目录（脚手架保证目录存在）。
    let root = std::env::temp_dir().join(format!("nb-review-summary-ok-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    nemesis_board::archive::ensure_scaffold(&root, 1, "p", "active").unwrap();

    let pid = deps
        .store
        .create_project(
            "总结项目",
            "项目描述乙",
            None,
            "",
            "",
            Some(root.to_str().unwrap()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    // active → in_progress → completed（状态机两跳，与自动流一致）。
    deps.store
        .update_project(
            pid,
            &nemesis_board::models::ProjectPatch {
                status: Some("in_progress".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    deps.store
        .update_project(
            pid,
            &nemesis_board::models::ProjectPatch {
                status: Some("completed".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    done_top_parent(&deps, pid, "总结父单");

    let provider = Arc::new(CapturingLlm {
        director_reply: None,
        negotiation_reply: None,
        prompts: std::sync::Mutex::new(Vec::new()),
        reply: "## 各任务做法\n按序完成。\n\n## 决策流摘要\n自动收口。\n\n## 最终结构\n单一父单。"
            .to_string(),
    });
    attach_loop(&deps, provider.clone());

    run_project_summary(&deps, pid)
        .await
        .expect("总结生成必须成功");
    // 事实清单（项目描述/任务行）必须进 prompt，供 LLM 依据撰写。
    let prompts = provider.prompts.lock().unwrap().join("\n");
    assert!(
        prompts.contains("项目描述乙") && prompts.contains("总结父单"),
        "事实清单必须进 prompt: {prompts}"
    );
    let target = root.join("docs").join("summary.md");
    let doc = std::fs::read_to_string(&target).expect("summary.md 必须落盘");
    assert!(doc.contains("AI 生成件"), "必须有 AI 生成件标注: {doc}");
    assert!(doc.contains("自动收口"), "LLM 正文必须原样写入");
    assert!(
        doc.contains("## 附录：档案结构") && doc.contains("archive/"),
        "必须附档案结构树: {doc}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// -------------------------------------------------------------------------
// Wave5 batch4: 重派漏斗深水区 —— pick Err 停车 / 预算保险丝双臂
// （非 unlimited 停车转人工 / unlimited WARN 续派发车）/ 换节点发车
// 全链 / dispatch_issue_core 重复闸拒绝的诚实留痕 / 停滞 WARN 前置两轮
// 同差距 / 解析失败（评审 LLM 自身故障）unlimited 与护栏双臂 /
// load_board_flags fail-closed。
// -------------------------------------------------------------------------

/// 给 deps.home 写一份只含 board 段的最小 config.json（load_board_flags
/// 走 nemesis_config::load_config，缺省字段全 serde default）。
fn write_board_cfg(home: &std::path::Path, board: serde_json::Value) {
    std::fs::write(
        home.join("config.json"),
        serde_json::json!({ "board": board }).to_string(),
    )
    .unwrap();
}

/// 必失败的 re: 锚点集 + 不含标志的交付（锚点短路 FAIL 的标准形态）。
const W5_FAIL_AC: &str = "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成";
const W5_FAIL_DELIVERY: &str = "## 结论\n交付完成";

/// 重派决策①：零派发历史 + FAIL → pick_redispatch_target 诚实 Err 臂
/// （⛔ 系统评论停车转人工，不发车不改状态）。
#[tokio::test]
async fn w5_redispatch_without_history_parks_with_pick_failure_comment() {
    use nemesis_board::{CommentType, IssueStatus};
    let (deps, _ws) = review_deps("w5-pick-err");
    let issue = issue_in_review(&deps.store, "无历史失败", W5_FAIL_AC, W5_FAIL_DELIVERY);

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("pick 失败必须诚实闭环不报错");
    assert!(reviewed, "停车也是闭环（Ok(true)）");

    let comments = deps.store.list_comments(issue.id).unwrap();
    let park = comments
        .iter()
        .find(|c| c.ctype == CommentType::System && c.content.contains("确定重派目标失败"))
        .expect("pick 失败必须落 ⛔ 系统评论");
    assert!(
        park.content.contains("无历史派发记录"),
        "错误原文透传: {}",
        park.content
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "停车保持 in_review"
    );
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 0);
}

/// 重派决策②：预算保险丝（max_total_redispatch=1 < 全链 2 派）+ 护栏
/// 模式 → 🛑 停车转人工，不发车。
#[tokio::test]
async fn w5_redispatch_budget_breach_stops_for_human_when_not_unlimited() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("w5-budget-stop");
    write_board_cfg(
        &deps.home,
        serde_json::json!({ "budget": { "max_total_redispatch": 1 } }),
    );
    let issue = issue_in_review(&deps.store, "预算停", W5_FAIL_AC, W5_FAIL_DELIVERY);
    seed_dispatch(&deps.store, "t-w5-bs-1", issue.id, "node-b");
    seed_dispatch(&deps.store, "t-w5-bs-2", issue.id, "node-b");

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("预算停必须闭环");
    assert!(reviewed);

    let comments = deps.store.list_comments(issue.id).unwrap();
    let stop = comments
        .iter()
        .find(|c| c.content.contains("自动重派预算超限"))
        .expect("🛑 预算超限评论在场");
    assert!(
        stop.content.contains("父单全链累计派发 2 次超过"),
        "超限项原文透传: {}",
        stop.content
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "护栏模式停车保持 in_review"
    );
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 2);
}

/// 重派决策③：同一预算超限 + unlimited_mode → 只 WARN 继续照常发车
///（保险丝非护栏的边界一致），落第 3 条派发、单据转 in_progress。
#[tokio::test]
async fn w5_redispatch_budget_breach_warns_and_continues_when_unlimited() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("w5-budget-warn");
    write_board_cfg(
        &deps.home,
        serde_json::json!({ "unlimited_mode": true, "budget": { "max_total_redispatch": 1 } }),
    );
    let issue = issue_in_review(&deps.store, "预算warn续派", W5_FAIL_AC, W5_FAIL_DELIVERY);
    seed_dispatch(&deps.store, "t-w5-bw-1", issue.id, "node-b");
    seed_dispatch(&deps.store, "t-w5-bw-2", issue.id, "node-b");

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("unlimited 预算 warn 必须继续闭环");
    assert!(reviewed);

    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        3,
        "WARN 后照常发车"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress,
        "重派发车转 in_progress"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("自动重派预算超限")),
        "unlimited 走 warn 臂，不落 🛑 停车评论"
    );
}

/// 重派决策④：换节点发车全链 —— node-c 连败 2 轮 + 在线 node-b →
/// 🔁 换节点评论 + 派发记账落到新 worker。
#[tokio::test]
async fn w5_redispatch_switch_comment_and_dispatch_to_fresh_node() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("w5-switch");
    // 在线候选（rpc_port 非 0 过闸；node-c 已是历史，ranked 次优 = node-b）。
    deps.cluster.handle_discovered_node(
        "node-b",
        "Node-B",
        vec!["127.0.0.1".to_string()],
        19011,
        "worker",
        "development",
        vec![],
        vec![],
        "standard",
    );
    let issue = issue_in_review_cluster(&deps.store, "连败换人发车", W5_FAIL_AC, W5_FAIL_DELIVERY);
    seed_dispatch(&deps.store, "t-w5-sw-1", issue.id, "node-c");
    seed_dispatch(&deps.store, "t-w5-sw-2", issue.id, "node-c");

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("换节点发车闭环");
    assert!(reviewed);

    let comments = deps.store.list_comments(issue.id).unwrap();
    let sw = comments
        .iter()
        .find(|c| c.content.contains("换节点执行"))
        .expect("🔁 换节点评论在场");
    assert!(
        sw.content.contains("node-b"),
        "评论带新目标: {}",
        sw.content
    );
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    assert_eq!(dispatches.len(), 3);
    assert_eq!(dispatches.last().unwrap().worker_id, "node-b");
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress
    );
}

/// 重派决策⑤：活跃派发在途 → 闭环-13 的并发让位预检先命中 →
/// **静默让位不落评论**（「请人工派发」文案对瞬时竞态是误导——数秒后并发
/// 触发源自己完成派发，且 ⛔ 会打断 /停车去重锚定的 system 评论链），
/// 不发车不炸流程。旧契约「dispatch_issue_core 重复闸拒绝 → ⛔ 留痕」
/// 已被让位预检取代，此锁钉住新契约防回退。
#[tokio::test]
async fn w5_redispatch_active_dispatch_yields_silently() {
    use nemesis_board::{CommentType, IssueStatus};
    let (deps, _ws) = review_deps("w5-dispatch-err");
    let issue = issue_in_review(&deps.store, "派发失败留痕", W5_FAIL_AC, W5_FAIL_DELIVERY);
    seed_dispatch(&deps.store, "t-w5-de-1", issue.id, "node-b");
    // 活跃（未完结）派发 → 让位预检必命中（先于 dispatch_issue_core）。
    deps.store
        .insert_dispatch(
            "t-w5-de-2",
            issue.id,
            "node-b",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("重派让位必须诚实闭环");
    assert!(reviewed);

    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.ctype == CommentType::System && c.content.contains("自动重派失败")),
        "让位臂不得落 ⛔ 评论（对瞬时态撒谎）：{:?}",
        comments
            .iter()
            .filter(|c| c.ctype == CommentType::System)
            .map(|c| &c.content)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        2,
        "不发新派发"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview
    );
}

/// 重派决策⑥：停滞可观测前置态 —— unlimited 两轮评审差距文本完全一致
/// （进 stale 分支），各落一条「## 差距」评论、每轮照常发车。
#[tokio::test]
async fn w5_redispatch_stale_gap_second_round_with_identical_gap_text() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("w5-stale");
    write_board_cfg(&deps.home, serde_json::json!({ "unlimited_mode": true }));
    let issue = issue_in_review(&deps.store, "停滞可观测", W5_FAIL_AC, W5_FAIL_DELIVERY);
    seed_dispatch(&deps.store, "t-w5-st-1", issue.id, "node-b");
    seed_dispatch(&deps.store, "t-w5-st-2", issue.id, "node-b");

    let reviewed1 = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("第一轮闭环");
    assert!(reviewed1);
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 3);

    // run 1 发车的派发行仍在途（state=dispatched）→ 置终态（模拟 worker
    // 回报完结），否则重派被 has_active_dispatch 闸诚实拒绝。
    let seeded = ["t-w5-st-1", "t-w5-st-2"];
    let inflight = deps
        .store
        .list_dispatches(issue.id)
        .unwrap()
        .into_iter()
        .find(|d| !seeded.contains(&d.task_id.as_str()))
        .expect("run 1 发车派发行在场");
    deps.store
        .finish_dispatch(
            &inflight.task_id,
            nemesis_board::models::dispatch_state::DONE,
        )
        .unwrap();

    // 派发把单转 in_progress → 拉回 in_review 触发同差距评审。
    deps.store
        .transition_issue(
            issue.id,
            IssueStatus::InReview,
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    let reviewed2 = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("第二轮闭环");
    assert!(reviewed2);
    // 重派落账带界收敛窗：insert 与 review_issue 同步域内（评审返回时行
    // 已在），但仪器化（llvm-cov）满载跑 2-3x 慢，会把 round-1 的 RPC
    // spawn 体（对不可达对端终结派发行 + ⛔ 评论）挤进断言窗口。2s 有界
    // 轮询只吸收调度抖动；真实拒绝仍会失败并带系统评论诊断。
    let mut dispatches = deps.store.list_dispatches(issue.id).unwrap();
    for _ in 0..20 {
        if dispatches.len() >= 4 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        dispatches = deps.store.list_dispatches(issue.id).unwrap();
    }
    assert_eq!(
        dispatches.len(),
        4,
        "第二轮重派必须发车（4 = 2 种子 + 两轮重派）。系统评论（⛔ 自动重派失败带底层拒绝原因）：{:?}",
        deps.store
            .list_comments(issue.id)
            .unwrap()
            .into_iter()
            .filter(|c| c.content.contains('⛔'))
            .map(|c| c.content)
            .collect::<Vec<_>>()
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let gap_comments: Vec<_> = comments
        .iter()
        .filter(|c| c.content.contains("## 差距"))
        .collect();
    assert_eq!(gap_comments.len(), 2, "两轮各落一条差距评论");
}

/// 解析失败臂①：评审 LLM 一路输出非 JSON + unlimited → 评审自身故障 ≠
/// 质量结论：恒转人工（🤷 评论），**不重派 worker**——unlimited_mode 只
/// 治理真实 verdict 的重派（web-FPS 无限重写循环根修）。
#[tokio::test]
async fn w5_parse_failed_unlimited_escalates_without_redispatch() {
    use nemesis_agent::r#loop::{AgentLoop, LlmMessage, LlmProvider, LlmResponse};
    use nemesis_agent::types::AgentConfig;
    use nemesis_board::IssueStatus;

    struct JunkProvider;
    #[async_trait::async_trait]
    impl LlmProvider for JunkProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<nemesis_agent::types::ChatOptions>,
            _tools: Vec<nemesis_agent::types::ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "这不是评审 JSON，只是一段散文。".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }

    let (mut deps, _ws) = review_deps("w5-parse-unl");
    write_board_cfg(&deps.home, serde_json::json!({ "unlimited_mode": true }));
    let agent_loop = AgentLoop::new(Box::new(JunkProvider), AgentConfig::default());
    deps.moderator_loop = Arc::new(parking_lot::RwLock::new(None));
    *deps.moderator_loop.write() = Some(Arc::new(agent_loop));

    // 无锚点（AC 空）→ 进语义项 → JunkProvider 连续解析失败。
    let issue = issue_in_review(&deps.store, "解析失败续派", "", "交付");
    seed_dispatch(&deps.store, "t-w5-pu-1", issue.id, "node-b");

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("unlimited 解析失败按转人工闭环");
    assert!(reviewed);

    let comments = deps.store.list_comments(issue.id).unwrap();
    let note = comments
        .iter()
        .find(|c| c.content.contains("验收评审自身失败"))
        .expect("🤷 评审自身失败转人工评论在场");
    assert!(
        note.content.contains("连续 3 轮无法解析"),
        "评论带失败原因分类: {}",
        note.content
    );
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "unlimited_mode 评审自身失败不重派 worker（不发车）"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "转人工不发车：状态保持 in_review"
    );
}

/// 解析失败臂②：护栏模式（非 unlimited）→ S 类挂起（评审自身故障持态，
/// 不等人不发车）。
#[tokio::test]
async fn w5_parse_failed_guardrail_escalates_to_human() {
    use nemesis_agent::r#loop::{AgentLoop, LlmMessage, LlmProvider, LlmResponse};
    use nemesis_agent::types::AgentConfig;
    use nemesis_board::IssueStatus;

    struct JunkProvider;
    #[async_trait::async_trait]
    impl LlmProvider for JunkProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<nemesis_agent::types::ChatOptions>,
            _tools: Vec<nemesis_agent::types::ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "同样不是评审 JSON。".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }

    let (mut deps, _ws) = review_deps("w5-parse-guard");
    // 默认 failure_retries=1：首轮解析失败落「自动重评」延迟链（60s 后
    // 异步重跑），不会同步出现挂起评论。本测试钉的是重评预算耗尽臂——
    // 关掉重评（0=关）直达 S 类挂起（与 n2_review_failure_retries_zero
    // 同款 pin）。
    write_board_config(&deps.home, r#"{"review":{"failure_retries":0}}"#);
    let agent_loop = AgentLoop::new(Box::new(JunkProvider), AgentConfig::default());
    deps.moderator_loop = Arc::new(parking_lot::RwLock::new(None));
    *deps.moderator_loop.write() = Some(Arc::new(agent_loop));

    let issue = issue_in_review(&deps.store, "解析失败转人工", "", "交付");

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("护栏解析失败必须诚实闭环");
    assert!(reviewed);

    let comments = deps.store.list_comments(issue.id).unwrap();
    let note = comments
        .iter()
        .find(|c| c.content.contains("已挂起自动验收"))
        .expect("⏸ 取证挂起评论在场");
    assert!(
        note.content.contains("验收评审自身失败"),
        "评论诚实归因评审系统: {}",
        note.content
    );
    assert!(
        note.content.contains("review.retrigger"),
        "挂起评论带恢复入口: {}",
        note.content
    );
    assert_eq!(deps.store.list_dispatches(issue.id).unwrap().len(), 0);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "S 类挂起保持 in_review"
    );
}

/// load_board_flags fail-closed：config.json 坏 JSON → 评审 Err 放弃
///（不拿默认值顶替用户配置）。
#[tokio::test]
async fn w5_review_issue_fails_closed_when_config_unreadable() {
    let (deps, _ws) = review_deps("w5-cfg-broken");
    std::fs::write(deps.home.join("config.json"), "{ not json").unwrap();
    let issue = issue_in_review(&deps.store, "配置坏", W5_FAIL_AC, W5_FAIL_DELIVERY);
    let err = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect_err("配置读失败必须 Err（fail-closed）");
    assert!(err.contains("config.json 读取失败"), "err={err}");
}

// ===========================================================================
// wave5：review_parent_issue 前置跳过四臂 + 子单汇总/
// 项目目录实物证据/锚点 PASS 评论臂 + 锚点 FAIL 确定性短路（免 LLM 直达
// 转人工）、spawn_selfcheck_second_stage error 臂、spawn_project_review
// Err/Ok(false) spawn 臂、review_project_completion 空父单 + 交付摘要 +
// 决策注记段、run_project_summary 急停/状态/档案目录/空任务/空回复/成功
// 落盘全臂、spawn_project_summary 失败留痕端到端。
// ===========================================================================

mod w5r2parent {
    use super::*;
    use nemesis_board::{Actor, CommentType, IssueStatus, NewComment, NewIssue};

    fn w5_deps(name: &str) -> (BoardReviewDeps, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("nb-w5r2parent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let store = Arc::new(
            nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"),
        );
        store.ensure_default_channels().unwrap();
        let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(
            nemesis_cluster::types::ClusterConfig {
                node_id: "node-a".to_string(),
                bind_address: "127.0.0.1:0".to_string(),
                peers: vec![],
                node_name: String::new(),
            },
        ));
        cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
        let deps = BoardReviewDeps {
            store,
            workspace: workspace.clone(),
            home: dir.clone(),
            moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
            identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(
                cluster.clone(),
            )),
            cluster,
            estop: Arc::new(nemesis_agent::estop::EstopState::new()),
            estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
            selfcheck: SelfcheckRegistry::new(),
            playtest: crate::board::review::PlaytestRegistry::new(),
            #[cfg(feature = "security")]
            security_slot: None,
        };
        (deps, workspace)
    }

    fn w5_issue(
        store: &nemesis_board::BoardStore,
        title: &str,
        parent: Option<i64>,
        project: Option<i64>,
        ac: &str,
    ) -> nemesis_board::Issue {
        store
            .create_issue(NewIssue {
                title: title.to_string(),
                priority: 2,
                acceptance_criteria: Some(ac.to_string()),
                creator: Actor::agent("node-a"),
                parent_issue_id: parent,
                project_id: project,
                ..Default::default()
            })
            .unwrap()
    }

    fn w5_in_review(store: &nemesis_board::BoardStore, id: i64) {
        let a = Actor::agent("node-a");
        store
            .transition_issue(id, IssueStatus::InProgress, &a)
            .unwrap();
        store
            .transition_issue(id, IssueStatus::InReview, &a)
            .unwrap();
    }

    fn w5_delivery(store: &nemesis_board::BoardStore, issue_id: i64, body: &str) {
        store
            .add_comment(NewComment {
                issue_id,
                author: Actor::agent("node-b"),
                content: body.to_string(),
                parent_id: None,
                ctype: CommentType::Delivery,
            })
            .unwrap();
    }

    /// ① 收口开关缺省关（无 config.json）→ flags 双保险臂 Ok(false)。
    #[tokio::test]
    async fn w5_parent_flags_off_skips() {
        let (deps, _ws) = w5_deps("flags-off");
        let parent = w5_issue(&deps.store, "父单-开关关", None, None, "");
        w5_in_review(&deps.store, parent.id);
        let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
        assert!(!reviewed, "auto_close_parent 缺省关必须跳过");
    }

    /// ② 父单不在 in_review（竞态让位人工）→ Ok(false)。
    #[tokio::test]
    async fn w5_parent_not_in_review_skips() {
        let (deps, _ws) = w5_deps("not-in-review");
        write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
        let parent = w5_issue(&deps.store, "父单-未送审", None, None, "");
        // 留在 backlog：不转 in_review。
        let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
        assert!(!reviewed, "非 in_review 必须让位人工");
    }

    /// ③ 子树存在 cancelled 单（SAN-08 隐藏缺口）→ 转人工 Ok(false)。
    #[tokio::test]
    async fn w5_parent_cancelled_subtree_skips() {
        let (deps, _ws) = w5_deps("cancelled-subtree");
        write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
        let parent = w5_issue(&deps.store, "父单-含缺口", None, None, "");
        w5_in_review(&deps.store, parent.id);
        let child = w5_issue(&deps.store, "被取消子单", Some(parent.id), None, "");
        deps.store
            .transition_issue(child.id, IssueStatus::Cancelled, &Actor::agent("node-a"))
            .unwrap();
        let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
        assert!(!reviewed, "cancelled 子树必须转人工");
    }

    /// ⑥ 取消落定级联阻塞下游依赖单（mixed 悬挂死锁根修回归锁 + 批 2
    /// 反转：环节不可抹除）：叶子单取消落定后，挂在依赖边上的下游
    /// backlog 单必须被级联**阻塞**——此前无机制接手（依赖闸只认 done、
    /// 状态机无自动 reopen）→ 永不派发死链 → 父单子树永远 mixed 悬挂
    /// （实况 NB-57 终局 → NB-58/59 死链 → NB-51 悬挂黄字）。反转后
    /// 下游以 Blocked + ⛔ 留痕显形等待恢复（不再取消）；Blocked 非终态
    /// 非 cancelled → 下游父单 sync 前置闸早退，父单保持原状（不推
    /// in_review、不写缺口、不响铃——可恢复形态不是缺口形态）。
    /// 流程恢复（2026-12-08）后终局收口漏斗已退役，取消侧直接驱动
    /// 级联落定单一出口 on_issue_settled（与人工 issue.cancel 同源）。
    #[tokio::test]
    async fn w5_settled_cancelled_cascades_dependents() {
        let (deps, _ws) = w5_deps("cascade-close");
        let leaf = w5_issue(&deps.store, "取消叶子单", None, None, "");
        let parent = w5_issue(&deps.store, "受影响父单", None, None, "");
        let downstream = w5_issue(&deps.store, "依赖死链单", Some(parent.id), None, "");
        deps.store
            .set_issue_dependencies(downstream.id, &[leaf.id])
            .unwrap();
        // 下游父单在途（供 sync 推进）；下游单挂 backlog（依赖闸未放行
        // 形态——实况 NB-58/59）。
        deps.store
            .transition_issue(parent.id, IssueStatus::InProgress, &Actor::agent("node-a"))
            .unwrap();

        // 取消 + 落定单一出口（与人工 issue.cancel 同一条路径）。
        deps.store
            .transition_issue(leaf.id, IssueStatus::Cancelled, &Actor::agent("node-a"))
            .unwrap();
        let cascaded = nemesis_web::handlers::board::on_issue_settled(
            &deps.store,
            Some(&deps.cluster),
            leaf.id,
            &Actor::system("board-review"),
        );
        assert!(
            !cascaded.is_empty(),
            "级联阻塞必须命中下游依赖单: {cascaded:?}"
        );
        assert_eq!(
            deps.store.get_issue(leaf.id).unwrap().status,
            IssueStatus::Cancelled
        );
        assert_eq!(
            deps.store.get_issue(downstream.id).unwrap().status,
            IssueStatus::Blocked,
            "下游依赖单必须被级联阻塞（批 2 反转：环节不可抹除）"
        );
        assert!(
            deps.store
                .list_comments(downstream.id)
                .unwrap()
                .iter()
                .any(|cm| cm.content.contains("阻塞等待恢复")),
            "级联阻塞单必须 ⛔ 留痕"
        );
        // 下游父单：Blocked 非终态非 cancelled → sync 前置闸早退，父单
        // 保持原状（可恢复形态不是缺口形态——不推 in_review、不写缺口、
        // 不响铃）。
        assert_eq!(
            deps.store.get_issue(parent.id).unwrap().status,
            IssueStatus::InProgress,
            "下游父单保持原状（阻塞可恢复，不进缺口评审）"
        );
        assert!(
            !deps
                .store
                .list_comments(parent.id)
                .unwrap()
                .iter()
                .any(|cm| cm.content.contains("子任务存在未完成项")),
            "无缺口快照（Blocked 不是缺口）"
        );
        assert!(
            !deps
                .store
                .list_notifications("agent", Some("node-a"), false, 50)
                .unwrap()
                .iter()
                .any(
                    |n| n.kind == nemesis_board::notification_kind::REMEDIATION_ALERT
                        && n.issue_id == Some(parent.id)
                ),
            "父单不响缺口铃（Blocked 不是缺口）"
        );
        let _ = std::fs::remove_dir_all(&deps.home);
    }

    /// ④ 全前置过 + 子单汇总（含/无 Delivery 两态）+ 项目目录实物证据
    /// （>200 文件诚实截断 + 内容节选）+ 锚点全过 PASS 评论 → 主 agent
    /// 未就绪 Ok(false)（无 LLM 也可达的全部前段）。
    #[tokio::test]
    async fn w5_parent_children_artifacts_anchor_pass_reaches_moderator_gate() {
        let (deps, ws) = w5_deps("artifacts-pass");
        write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);

        // 项目目录：210 个小文件（>200 触发清单截断）+ 1 个可读节选文本。
        let proj_dir = ws.join("proj-artifacts");
        std::fs::create_dir_all(&proj_dir).unwrap();
        for i in 0..210 {
            std::fs::write(proj_dir.join(format!("f{i:03}.txt")), "x").unwrap();
        }
        std::fs::write(proj_dir.join("report.md"), "产物齐全说明").unwrap();

        let project = deps
            .store
            .create_project(
                "实物证据项目",
                "",
                None,
                "",
                "",
                Some(proj_dir.to_str().unwrap()),
                None,
                nemesis_board::PROJECT_TYPE_PROJECT_DEV,
            )
            .unwrap();
        let parent = w5_issue(
            &deps.store,
            "父单-实物验收",
            None,
            Some(project.id),
            "[CHECK] re:子任务",
        );
        w5_in_review(&deps.store, parent.id);
        let c1 = w5_issue(&deps.store, "子单-有交付", Some(parent.id), None, "");
        w5_delivery(
            &deps.store,
            c1.id,
            "## 结论\n完成\n## 交付物清单\n无\n## 自检结果\n过\n",
        );
        let c2 = w5_issue(&deps.store, "子单-无交付", Some(parent.id), None, "");

        let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
        assert!(!reviewed, "无 moderator 必须在收口评审门前返回");
        let comments = deps.store.list_comments(parent.id).unwrap();
        assert!(
            comments
                .iter()
                .any(|c| c.content.contains("✅ 客观锚点检查通过")),
            "锚点全过必须落 PASS 评论: {:?}",
            comments.iter().map(|c| &c.content).collect::<Vec<_>>()
        );
        assert_eq!(
            deps.store.get_issue(c1.id).unwrap().status,
            IssueStatus::Backlog
        );
        assert_eq!(
            deps.store.get_issue(c2.id).unwrap().status,
            IssueStatus::Backlog
        );
    }

    /// ⑤ 锚点 FAIL → 确定性短路（跳过 LLM）→ 转人工评论 + parent_escalate
    /// _human 入账，状态保持 in_review。
    #[tokio::test]
    async fn w5_parent_anchor_fail_short_circuits_to_human() {
        let (deps, _ws) = w5_deps("anchor-fail");
        // parent_remediation_max=0：本测钉「锚点 FAIL → 转人工」语义（默认
        // 开启时 FAIL 带差距会先走自动返工承接，见 parent_llm_fail_auto_
        // remediates_via_rework_child）。
        write_board_config(
            &deps.home,
            r#"{"auto_close_parent":true,"review":{"parent_remediation_max":0}}"#,
        );
        // 总监穷尽适配（停车出口接总监批3）：判不可达成 → 转人工终局语义对齐。
        attach_loop(
            &deps,
            Arc::new(CapturingLlm {
                director_reply: Some(director_infeasible_reply()),
                negotiation_reply: None,
                prompts: std::sync::Mutex::new(Vec::new()),
                reply: review_json("FAIL", ""),
            }),
        );
        let parent = w5_issue(
            &deps.store,
            "父单-锚点必败",
            None,
            None,
            "[CHECK] re:绝不存在于任何汇总的锚点词QQQ",
        );
        w5_in_review(&deps.store, parent.id);

        let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
        assert!(reviewed, "FAIL 短路也要闭环（转人工评论+入账）");
        assert_eq!(
            deps.store.get_issue(parent.id).unwrap().status,
            IssueStatus::InReview,
            "FAIL 保持 in_review 等人工"
        );
        let comments = deps.store.list_comments(parent.id).unwrap();
        assert!(
            comments
                .iter()
                .any(|c| c.content.contains("父单收口验收未定案") && c.content.contains("差距")),
            "必须落转人工评论（含差距段）: {:?}",
            comments.iter().map(|c| &c.content).collect::<Vec<_>>()
        );
        assert_eq!(
            decided_word(&deps.store, parent.id).as_deref(),
            Some("parent_escalate_human")
        );
    }

    /// ⑥ spawn_selfcheck_second_stage error 臂：worker 回报失败 → S 类
    /// 挂起评论（取证闭环本轮未完成，恢复后自动重入；fire-and-forget →
    /// sleep 等落地）。
    #[tokio::test]
    async fn w5_spawn_selfcheck_error_posts_manual_comment() {
        let (deps, _ws) = w5_deps("selfcheck-err");
        let issue = w5_issue(&deps.store, "取证失败单", None, None, "");
        spawn_selfcheck_second_stage(
            deps.clone(),
            issue.id,
            "error".into(),
            "worker 炸了".into(),
            None,
        );
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let comments = deps.store.list_comments(issue.id).unwrap();
        assert!(
            comments
                .iter()
                .any(|c| c.content.contains("自检取证挂起自动处理")
                    && c.content.contains("review.retrigger")),
            "error 回报必须落取证挂起评论: {:?}",
            comments.iter().map(|c| &c.content).collect::<Vec<_>>()
        );
    }

    /// ⑦ spawn_project_review Err 臂：config.json 是目录 → load_board_flags
    /// 读失败 → Err warn（fire-and-forget 不炸）。
    #[tokio::test]
    async fn w5_spawn_project_review_err_arm_config_unreadable() {
        let (deps, _ws) = w5_deps("proj-err-arm");
        std::fs::remove_file(deps.home.join("config.json")).ok();
        std::fs::create_dir_all(deps.home.join("config.json")).unwrap();
        spawn_project_review(deps.clone(), 424242);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // 无 panic / 无窗口即为臂已走（Err 只 warn）。
    }

    /// ⑧ spawn_project_review Ok(false) 臂：项目已 completed → 诚实跳过。
    #[tokio::test]
    async fn w5_spawn_project_review_completed_project_skips() {
        let (deps, _ws) = w5_deps("proj-completed");
        write_board_config(
            &deps.home,
            r#"{"auto_review":true,"review":{"auto_close_project":true}}"#,
        );
        let pid = deps
            .store
            .create_project(
                "已完成项目",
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
        deps.store
            .update_project(
                pid,
                &nemesis_board::ProjectPatch {
                    status: Some("in_progress".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        deps.store
            .update_project(
                pid,
                &nemesis_board::ProjectPatch {
                    status: Some("completed".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        spawn_project_review(deps.clone(), pid);
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(deps.store.get_project(pid).unwrap().status, "completed");
    }

    /// ⑨ review_project_completion：空父单臂 + 交付摘要段（父单 Delivery
    /// 在场）+ 子单决策注记段（auto_decide activity 带 decision 键）。
    #[tokio::test]
    async fn w5_project_completion_empty_parents_and_summary_segments() {
        // ⑨a 空父单 → 防御性复核跳过。
        let (deps, _ws) = w5_deps("proj-empty-parents");
        write_board_config(
            &deps.home,
            r#"{"auto_review":true,"review":{"auto_close_project":true}}"#,
        );
        let pid0 = deps
            .store
            .create_project(
                "无单项目",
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
        let reviewed = review_project_completion(&deps, pid0).await.unwrap();
        assert!(!reviewed, "空父单必须跳过");

        // ⑨b 全前置过 → 汇总段（父单 Delivery + 子单决策注记）→ 评审门前
        // Ok(false)。
        let (deps2, _ws2) = w5_deps("proj-summary-segments");
        write_board_config(
            &deps2.home,
            r#"{"auto_review":true,"review":{"auto_close_project":true}}"#,
        );
        let pid = deps2
            .store
            .create_project(
                "汇总段项目",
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
        let parent = w5_issue(&deps2.store, "已done父单", None, Some(pid), "");
        w5_in_review(&deps2.store, parent.id); // 先推到 in_review 便于落交付
        w5_delivery(&deps2.store, parent.id, "父单交付正文");
        deps2
            .store
            .transition_issue(parent.id, IssueStatus::Done, &Actor::agent("node-a"))
            .unwrap();
        let child = w5_issue(&deps2.store, "已done子单", Some(parent.id), Some(pid), "");
        deps2
            .store
            .transition_issue(child.id, IssueStatus::Done, &Actor::agent("node-a"))
            .unwrap();
        // 子单 auto_decide 活动带 decision 键 → verdict_note Some 臂。
        deps2
            .store
            .add_activity(
                child.id,
                &Actor::agent("node-a"),
                "auto_decide",
                Some(r#"{"decision":"accept"}"#),
            )
            .unwrap();

        let reviewed = review_project_completion(&deps2, pid).await.unwrap();
        assert!(!reviewed, "无 moderator 必须在评审门前 Ok(false)");
    }

    /// ⑩ run_project_summary 前置失败臂：急停 / 状态非 completed / 档案
    /// 目录不存在。
    #[tokio::test]
    async fn w5_run_project_summary_estop_status_and_bad_dir() {
        let (deps, _ws) = w5_deps("summary-guards");
        let pid = deps
            .store
            .create_project(
                "守卫项目",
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

        // 急停臂。
        deps.estop.trigger();
        let err = run_project_summary(&deps, pid).await.unwrap_err();
        assert!(err.contains("急停"), "急停必须拒跑: {err}");
        deps.estop.release();

        // 状态非 completed 臂（active 缺省）。
        let err = run_project_summary(&deps, pid).await.unwrap_err();
        assert!(err.contains("completed"), "非 completed 必须跳过: {err}");

        // completed + 目录不存在臂（project_archive_root !is_dir）。
        // ProjectPatch 无 directory 键——坏目录项目须建单时绑定。
        let pid_bad = deps
            .store
            .create_project(
                "坏目录项目",
                "",
                None,
                "",
                "",
                Some("Z:/definitely/not/here-nb-w5"),
                None,
                nemesis_board::PROJECT_TYPE_PROJECT_DEV,
            )
            .unwrap()
            .id;
        deps.store
            .update_project(
                pid_bad,
                &nemesis_board::ProjectPatch {
                    status: Some("in_progress".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        deps.store
            .update_project(
                pid_bad,
                &nemesis_board::ProjectPatch {
                    status: Some("completed".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let err = run_project_summary(&deps, pid_bad).await.unwrap_err();
        assert!(err.contains("档案目录不存在"), "坏目录必须 Err: {err}");
    }

    /// ⑪ run_project_summary 空任务臂 + LLM 空回复臂（moderator 在场）。
    #[tokio::test]
    async fn w5_run_project_summary_empty_issues_and_empty_reply() {
        // ⑪a 空任务：completed + 目录就绪 + loop 在场，但项目无单。
        let (deps, dir) = w5_deps("summary-empty-issues");
        let archive = dir.join("archive-a");
        std::fs::create_dir_all(&archive).unwrap();
        let pid = deps
            .store
            .create_project(
                "空任务项目",
                "",
                None,
                "",
                "",
                Some(archive.to_str().unwrap()),
                None,
                nemesis_board::PROJECT_TYPE_PROJECT_DEV,
            )
            .unwrap()
            .id;
        deps.store
            .update_project(
                pid,
                &nemesis_board::ProjectPatch {
                    status: Some("in_progress".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        deps.store
            .update_project(
                pid,
                &nemesis_board::ProjectPatch {
                    status: Some("completed".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        attach_loop(
            &deps,
            Arc::new(CapturingLlm {
                director_reply: None,
                negotiation_reply: None,
                prompts: std::sync::Mutex::new(Vec::new()),
                reply: "总结正文".to_string(),
            }),
        );
        let err = run_project_summary(&deps, pid).await.unwrap_err();
        assert!(err.contains("项目无任务"), "空任务必须 Err: {err}");

        // ⑪b LLM 空回复：放一张父单再跑；moderator 换成空回复 loop
        //（OnceLock set-once → 必须新槽；同 store 复用项目行）。
        let parent = w5_issue(&deps.store, "唯一父单", None, Some(pid), "");
        w5_in_review(&deps.store, parent.id);
        deps.store
            .transition_issue(parent.id, IssueStatus::Done, &Actor::agent("node-a"))
            .unwrap();
        let deps2 = BoardReviewDeps {
            store: deps.store.clone(),
            workspace: deps.workspace.clone(),
            home: deps.home.clone(),
            moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
            cluster: deps.cluster.clone(),
            identity: deps.identity.clone(),
            estop: Arc::new(nemesis_agent::estop::EstopState::new()),
            estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
            selfcheck: SelfcheckRegistry::new(),
            playtest: crate::board::review::PlaytestRegistry::new(),
            #[cfg(feature = "security")]
            security_slot: None,
        };
        attach_loop(
            &deps2,
            Arc::new(CapturingLlm {
                director_reply: None,
                negotiation_reply: None,
                prompts: std::sync::Mutex::new(Vec::new()),
                reply: String::new(),
            }),
        );
        // 真实契约（wave5_findings_B F）：空回复在 loop 内被 turn_guard
        // 退化三判拦截并 nudge 重试，max_turns=1 无续轮 → 报兜底 Done 文本；
        // run_detached「Done 优先」恒 Ok(非空)——board_review.rs:2946 的
        // 「LLM 返回空内容」Err 臂结构性不可达。这里固化真实行为：兜底文本
        // 照常成文落盘，函数 Ok。
        run_project_summary(&deps2, pid)
            .await
            .expect("兜底 Done 文本必须照常成文");
        let summary = dir.join("archive-a").join("docs").join("summary.md");
        assert!(summary.exists(), "兜底总结必须落盘: {}", summary.display());
    }

    /// ⑫ run_project_summary 成功臂：summary.md 落盘（docs）+ timeline。
    #[tokio::test]
    async fn w5_run_project_summary_success_writes_docs_summary() {
        let (deps, dir) = w5_deps("summary-success");
        let archive = dir.join("archive-b");
        std::fs::create_dir_all(&archive).unwrap();
        let pid = deps
            .store
            .create_project(
                "成功总结项目",
                "描述在",
                None,
                "",
                "",
                Some(archive.to_str().unwrap()),
                None,
                nemesis_board::PROJECT_TYPE_PROJECT_DEV,
            )
            .unwrap()
            .id;
        deps.store
            .update_project(
                pid,
                &nemesis_board::ProjectPatch {
                    status: Some("in_progress".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        deps.store
            .update_project(
                pid,
                &nemesis_board::ProjectPatch {
                    status: Some("completed".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let parent = w5_issue(&deps.store, "父单甲", None, Some(pid), "");
        deps.store
            .transition_issue(parent.id, IssueStatus::Done, &Actor::agent("node-a"))
            .unwrap();
        attach_loop(
            &deps,
            Arc::new(CapturingLlm {
                director_reply: None,
                negotiation_reply: None,
                prompts: std::sync::Mutex::new(Vec::new()),
                reply: "项目按期收口，产物齐全。".to_string(),
            }),
        );

        run_project_summary(&deps, pid).await.expect("总结必须成功");
        let summary = archive.join("docs").join("summary.md");
        assert!(summary.exists(), "summary.md 必须落盘");
        let body = std::fs::read_to_string(&summary).unwrap();
        assert!(
            body.contains("AI 生成件") && body.contains("项目按期收口"),
            "总结必须含头注与 LLM 正文: {body}"
        );
        let timeline = std::fs::read_to_string(archive.join("timeline.jsonl")).unwrap_or_default();
        assert!(timeline.contains("summary"), "timeline 必须落 summary 事件");
    }

    /// ⑬ spawn_project_summary 失败留痕端到端（estop 臂 → fail note 落
    /// 顶层父单 System 评论）。
    #[tokio::test]
    async fn w5_spawn_project_summary_fail_note_end_to_end() {
        let (deps, _ws) = w5_deps("summary-spawn-fail");
        let pid = deps
            .store
            .create_project(
                "派发总结项目",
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
        let parent = w5_issue(&deps.store, "顶层父单", None, Some(pid), "");
        deps.estop.trigger(); // run_project_summary 立即 Err → fail note
        spawn_project_summary(deps.clone(), pid);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        let comments = deps.store.list_comments(parent.id).unwrap();
        assert!(
            comments.iter().any(
                |c| c.ctype == CommentType::System && c.content.contains("AI 收口总结生成失败")
            ),
            "失败必须落父单 System 评论: {:?}",
            comments.iter().map(|c| &c.content).collect::<Vec<_>>()
        );
    }
}

// ---------- is_system_terminal_text（压测①b：重试防污染） ----------

#[test]
fn system_terminal_text_matches_engine_done_forms() {
    // 与引擎 Done 构造点逐一对应（run_loop/recovery/tool_batch/turn_guard）。
    assert!(super::is_system_terminal_text(
        "已在定时任务预算 1 轮工具调用后暂停，已完成的工作已保存。定时任务未被删除，下次触发时会重新获得预算。"
    ));
    assert!(super::is_system_terminal_text(
        "已在 20 轮工具调用后暂停，已完成的工作已保存。发送下一条消息可继续，或调大 max_tool_iterations（设为 0 表示不限）。"
    ));
    assert!(super::is_system_terminal_text("已取消"));
    assert!(super::is_system_terminal_text(
        "⛔ 已急停 (E-STOP) — 已停止当前任务。发送 `nemesisbot estop --release` 恢复。"
    ));
    assert!(super::is_system_terminal_text(
        "⛔ 已急停 (E-STOP) — LLM 调用已中断。发送 `nemesisbot estop --release` 恢复。"
    ));
    assert!(super::is_system_terminal_text(
        "⛔ HOOK BLOCKED [layer:hook|policy:llm_hook] x — denied."
    ));
    assert!(super::is_system_terminal_text(
        "（模型多次未给出有效答复，已停止重试。请重试或换一种问法。）"
    ));
}

/// （2026-12-24 续跑吞结论修复）通知型合成形态：通知 + "\n" + 澄清行 +
/// 分隔符 + 持有正文。急停/暂停/hook/GiveUp 的 marker 在首段通知里
/// contains 照常命中；取消原本靠整串比对，合成后失效——靠新增澄清行
/// marker 兜住。
#[test]
fn system_terminal_text_matches_composed_forms() {
    const SEP: &str = "\n\n---\n\n";
    // 取消合成（修复前漏检的形态——整串比对失效，澄清行 marker 兜底）。
    assert!(super::is_system_terminal_text(&format!(
        "已取消\n（以下为取消前已完成的结论）{SEP}此前已写了一半的结论正文"
    )));
    // 急停合成（marker 在首段，不受合成影响）。
    assert!(super::is_system_terminal_text(&format!(
        "⛔ 已急停 (E-STOP) — 已停止当前任务。\n（以下为急停前已完成的结论）{SEP}已产出的正文"
    )));
    // 暂停合成。
    assert!(super::is_system_terminal_text(&format!(
        "已在 20 轮工具调用后暂停，已完成的工作已保存。\n（以下为通知前已产出的正文）{SEP}已产出的正文"
    )));
    // GiveUp 合成。
    assert!(super::is_system_terminal_text(&format!(
        "（模型多次未给出有效答复，已停止重试。请重试或换一种问法。）\n（以下为通知前已产出的正文）{SEP}片段"
    )));
    // 模型回复型合成（compose_final，无通知无澄清行）不是系统文本——
    // 照常走评审，不受分段形态影响。
    assert!(!super::is_system_terminal_text(&format!(
        "第一段结论{SEP}最终结论正文"
    )));
}

#[test]
fn system_terminal_text_does_not_flag_legit_review_output() {
    // 评审 JSON 正常内容（含偶现同词）不得误伤——否则真评审结论被当污染丢弃。
    let legit =
        r#"{"verdict":"pass","reasons":["交付齐全，其中已取消的旧任务不要求覆盖"],"gap":""}"#;
    assert!(!super::is_system_terminal_text(legit));
    assert!(!super::is_system_terminal_text(
        "{\"verdict\":\"fail\",\"reasons\":[],\"gap\":\"estop 按钮文案缺失\"}"
    ));
    // 空串/纯空白不是系统文本（交给 parse_review 走正常失败路径）。
    assert!(!super::is_system_terminal_text(""));
    assert!(!super::is_system_terminal_text("   \n"));
}

// ---------- 双根锚点核验（根修回归锁）----------
// 档案管线把 worker 产物合并在项目目录（主 workspace 根没有文件）——
// 挂项目单子的 file: 锚点必须能经项目目录 fallback 核验通过，否则合格
// 交付被锚点短路 FAIL 无限重派（web-FPS 实证：5 锚点全败 os
// error 2 → 首派即重派）。

#[tokio::test]
async fn subissue_file_anchor_passes_via_project_dir_fallback() {
    use nemesis_board::{Actor, CommentType, IssueStatus, NewComment, NewIssue};

    let (deps, ws) = review_deps("anchor-dual-root");
    let reviewer = Actor::agent("node-a");

    // 项目目录（档案管线合并产物落点）带锚点文件；主 workspace 根刻意不写
    //（= 现场：worker 只在 exec 副本产出，合并只进项目目录）。
    let proj_dir = ws.parent().unwrap().join("anchor-dual-root-projdir");
    std::fs::create_dir_all(proj_dir.join("fps-game/src")).unwrap();
    std::fs::write(
        proj_dir.join("fps-game/src/weapons.js"),
        "export const WEAPON_DEFS = [];\n",
    )
    .unwrap();
    let project = deps
        .store
        .create_project(
            "双根",
            "d",
            None,
            "",
            "",
            Some(proj_dir.to_str().unwrap()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();

    let issue = deps
        .store
        .create_issue(NewIssue {
            title: "C2 武器层".into(),
            description: String::new(),
            priority: 2,
            acceptance_criteria: Some(
                "[CHECK] file:fps-game/src/weapons.js exists\n[CHECK] file:fps-game/src/weapons.js contains:WEAPON_DEFS"
                    .into(),
            ),
            creator: reviewer.clone(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: Actor::agent("node-b"),
            content: "## 结论\n交付完成，weapons.js 已落盘。".into(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    // 锚点经项目目录 fallback 全过 → 进 LLM 臂 → moderator_loop 空槽诚实
    // 跳过（Ok(false)）；若 fallback 失效则锚点短路 FAIL → 重派（Ok(true)）。
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("评审必须闭环不报错");
    assert!(
        !reviewed,
        "锚点应经项目目录 fallback 通过并止于 LLM 未就绪跳过（非短路 FAIL）"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("客观锚点检查通过")),
        "锚点 PASS 评论应落库（fallback 命中）"
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("逐条差距")),
        "不得出现锚点失败短路"
    );
    let _ = std::fs::remove_dir_all(&proj_dir);
}

// ---------- -A 交付守卫（write_back_board_dispatch） ----------

/// 守卫测试夹具：临时 store + issue + 一条 RUNNING 派发行。
fn wb_store(
    tag: &str,
) -> (
    std::path::PathBuf,
    std::sync::Arc<nemesis_board::BoardStore>,
    i64,
    String,
) {
    let dir = std::env::temp_dir().join(format!("nb-wb-guard-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store =
        std::sync::Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap());
    let issue = store
        .create_issue(nemesis_board::NewIssue {
            title: "守卫单".into(),
            ..Default::default()
        })
        .unwrap();
    let task_id = format!("task-{tag}-1");
    // 派发前置状态：单据在执行中（写回的 in_review 转移以 InProgress 为前提）。
    store
        .transition_issue(
            issue.id,
            nemesis_board::IssueStatus::InProgress,
            &nemesis_board::Actor::system("t"),
        )
        .unwrap();
    store
        .insert_dispatch(
            &task_id,
            issue.id,
            "node-w",
            &nemesis_board::Actor::system("t"),
        )
        .unwrap();
    (dir, store, issue.id, task_id)
}

/// A：status 成功但回传是系统终态文本（急停）→ 交付守卫拦截，
/// 按任务失败处置（FAILED + ⛔ 评论 + fail_class 标记），单据仍进
/// in_review（失败走同一验收决策链，不是悄悄吞掉）。
#[test]
fn delivery_guard_blocks_system_terminal_text() {
    let (dir, store, issue_id, task_id) = wb_store("estop");
    let out = crate::commands::gateway::write_back_board_dispatch(
        &Some(store.clone()),
        &dir,
        &task_id,
        "ok",
        "(E-STOP) emergency stop triggered mid-task",
        "",
        None,
    );
    assert!(out.is_board_task);
    assert!(out.settled);
    assert_eq!(out.issue_for_review, Some(issue_id));
    let disp = store.get_dispatch(&task_id).unwrap().unwrap();
    assert_eq!(disp.state, nemesis_board::models::dispatch_state::FAILED);
    let issue = store.get_issue(issue_id).unwrap();
    assert_eq!(issue.status, nemesis_board::IssueStatus::InReview);
    let comments = store.list_comments(issue_id).unwrap();
    let guard = comments
        .iter()
        .find(|c| c.content.contains("交付守卫拦截"))
        .expect("guard comment must exist");
    assert!(
        guard.content.contains("E-STOP"),
        "原文应留痕：{}",
        guard.content
    );
    assert!(
        guard
            .content
            .contains("fail_class: delivery_guard_terminal_text"),
        "fail_class 应标记：{}",
        guard.content
    );
}

/// A：空串回传同样触发守卫（worker 没说话不等于任务完成）。
#[test]
fn delivery_guard_blocks_empty_response() {
    let (dir, store, issue_id, task_id) = wb_store("empty");
    let out = crate::commands::gateway::write_back_board_dispatch(
        &Some(store.clone()),
        &dir,
        &task_id,
        "ok",
        "   ",
        "",
        None,
    );
    assert!(out.settled);
    let disp = store.get_dispatch(&task_id).unwrap().unwrap();
    assert_eq!(disp.state, nemesis_board::models::dispatch_state::FAILED);
    let comments = store.list_comments(issue_id).unwrap();
    assert!(comments.iter().any(|c| c.content.contains("交付守卫拦截")));
}

/// A 对照组：status=error 时系统终态文本走既有失败路径（⛔ worker
/// 汇报失败），守卫不重复触发（守卫只在 status 成功臂生效）。
#[test]
fn error_status_bypasses_guard_uses_plain_failure_path() {
    let (dir, store, issue_id, task_id) = wb_store("err");
    let out = crate::commands::gateway::write_back_board_dispatch(
        &Some(store.clone()),
        &dir,
        &task_id,
        "error",
        "(E-STOP) estop text on the error path",
        "worker_aborted",
        None,
    );
    assert!(out.settled);
    let disp = store.get_dispatch(&task_id).unwrap().unwrap();
    assert_eq!(disp.state, nemesis_board::models::dispatch_state::FAILED);
    let comments = store.list_comments(issue_id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("⛔ worker 汇报失败")),
        "应走普通失败评论：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("交付守卫拦截")),
        "error 臂不得触发交付守卫"
    );
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("fail_class: worker_aborted")),
        "入参 fail_class 应原样落评论"
    );
}

/// A 对照组：正常交付（有内容、非系统终态）不触发守卫，DONE + 交付
/// 评论，in_review 照常。
#[test]
fn normal_delivery_skips_guard() {
    let (dir, store, issue_id, task_id) = wb_store("normal");
    let out = crate::commands::gateway::write_back_board_dispatch(
        &Some(store.clone()),
        &dir,
        &task_id,
        "ok",
        "任务已完成：修改了 config.rs 并通过全部测试。证据：测试输出 4 passed。",
        "",
        None,
    );
    assert!(out.settled);
    assert_eq!(out.issue_for_review, Some(issue_id));
    let disp = store.get_dispatch(&task_id).unwrap().unwrap();
    assert_eq!(disp.state, nemesis_board::models::dispatch_state::DONE);
    let comments = store.list_comments(issue_id).unwrap();
    assert!(
        !comments.iter().any(|c| c.content.contains("交付守卫拦截")),
        "正常交付不得触发守卫"
    );
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("✅ worker 汇报完成")),
        "无格式汇报诚实降级为普通完成评论"
    );
}

// ---------- 缺陷闸门（机制加固）：扫描语义 + 父单/项目闸 ----------

/// 扫描纯语义：trim_start 后**行首** `[]`/`[]` 算声明（缩进也算——
/// trim_start 语义；正文提及、`[]` 非、`[FIXEDX]` 非）；`[FIXED]` FIFO
/// 只关最早一条在账缺陷，多余 FIXED 无在账 = 空操作。
#[test]
fn defect_scan_line_start_and_fifo_semantics() {
    use nemesis_board::{Actor, CommentType, NewComment, NewIssue};
    let dir = std::env::temp_dir().join(format!("nb-m8-scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(NewIssue {
            title: "扫描单".into(),
            ..Default::default()
        })
        .unwrap();
    let comment = |content: &str, ctype: CommentType| {
        store
            .add_comment(NewComment {
                issue_id: issue.id,
                author: Actor::agent("w"),
                content: content.to_string(),
                parent_id: None,
                ctype,
            })
            .unwrap();
    };

    comment(
        "完成，遗留：\n[P0] 崩溃一\n缩进也算（trim_start 语义）：\n  [P1] 崩溃一乙\n正文提及 [P0] 不算行首\n[P2] 三档不算\n[FIXEDX] 非闭环标记",
        CommentType::Delivery,
    );
    let open = scan_unclosed_defects(&store, std::slice::from_ref(&issue)).unwrap();
    assert_eq!(open.len(), 2, "行首 P0 + 缩进 P1 入账，其余不算: {open:?}");
    assert_eq!(open[0].severity, "P0");
    assert_eq!(open[0].snippet, "崩溃一", "描述须去掉标记前缀");
    assert_eq!(open[1].severity, "P1");
    assert_eq!(open[1].snippet, "崩溃一乙");

    comment("[P1] 崩溃二", CommentType::Comment);
    let open = scan_unclosed_defects(&store, std::slice::from_ref(&issue)).unwrap();
    assert_eq!(open.len(), 3, "三条声明都在账: {open:?}");

    // FIFO：一条 FIXED 只关最早（崩溃一），其余保持在账。闭环只认
    // Delivery（拆闸方向只走正式交付通道）。
    comment("[FIXED] 崩溃一已修复", CommentType::Delivery);
    let open = scan_unclosed_defects(&store, std::slice::from_ref(&issue)).unwrap();
    assert_eq!(open.len(), 2, "FIFO 只关最早一条: {open:?}");
    assert_eq!(open[0].snippet, "崩溃一乙", "剩余的应是后声明那些");
    assert_eq!(open[1].snippet, "崩溃二", "剩余的应是后声明那些");

    // 负向锁：非 Delivery（Discussion/Comment/system…）评论行首
    // [FIXED] 不闭环——任何能落讨论评论的路径不得借此清空在账缺陷。
    comment("[FIXED] 崩溃一乙讨论区闭环", CommentType::Comment);
    let open = scan_unclosed_defects(&store, std::slice::from_ref(&issue)).unwrap();
    assert_eq!(open.len(), 2, "Comment 形 [FIXED] 不得闭环: {open:?}");

    // 逐条闭环（Delivery）+ 多余 FIXED（无在账缺陷）= 空操作不炸。
    comment("[FIXED]", CommentType::Delivery);
    comment("[FIXED] 多余闭环", CommentType::Delivery);
    let open = scan_unclosed_defects(&store, &[issue]).unwrap();
    assert!(open.is_empty(), "全部闭环后应无在账: {open:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 父单缺陷闸门：子单交付行首 [] → 自动收口确定性转人工（不进语义评审
/// ——否则 loop 缺位臂会 Ok(false) 跳过而非转人工），评论留痕 + 审计入账。
#[tokio::test]
async fn parent_defect_gate_blocks_auto_close() {
    use nemesis_board::{CommentType, IssueStatus, NewComment, NewIssue};

    let (deps, _ws) = review_deps("parent-defect-gate");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_close_parent":true}}"#,
    )
    .unwrap();
    // 总监穷尽适配（停车出口接总监批3）：判不可达成 → 缺陷闸停车断言语义对齐。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", ""),
        }),
    );
    let creator = nemesis_board::Actor::agent("node-a");
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "缺陷父单".to_string(),
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let child = deps
        .store
        .create_issue(NewIssue {
            title: "缺陷子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InReview, &creator)
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: child.id,
            author: nemesis_board::Actor::agent("node-w"),
            content: "任务完成，但发现遗留问题：\n[P0] 登录接口在并发下崩溃（复现率 30%）"
                .to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(reviewed, "缺陷闸门转人工应闭环");
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview,
        "缺陷闸门转人工（保持 in_review）"
    );
    let comments = deps.store.list_comments(parent.id).unwrap();
    let gate = comments
        .iter()
        .find(|c| c.content.contains("[缺陷闸门]"))
        .expect("父单必须有缺陷闸门评论");
    assert!(
        gate.content.contains(&child.number),
        "评论须含声明单号 {}: {}",
        child.number,
        gate.content
    );
    assert!(
        gate.content.contains("登录接口在并发下崩溃"),
        "评论须含缺陷描述: {}",
        gate.content
    );
    let acts = deps.store.list_activity(parent.id).unwrap();
    assert!(
        acts.iter().any(|a| {
            a.action == "auto_decide"
                && a.details
                    .as_deref()
                    .is_some_and(|d| d.contains("parent_defect_gate"))
        }),
        "缺陷闸门决策必须入审计账"
    );
}

/// 对照组：声明已被行首 [FIXED] 闭环 → 闸门放行（无缺陷评论），落回既有
/// 语义臂（loop 缺位诚实跳过 Ok(false)），自动收口链恢复原状。
#[tokio::test]
async fn parent_defect_gate_fixed_recovers_auto_flow() {
    use nemesis_board::{CommentType, IssueStatus, NewComment, NewIssue};

    let (deps, _ws) = review_deps("parent-defect-fixed");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"auto_close_parent":true}}"#,
    )
    .unwrap();
    let creator = nemesis_board::Actor::agent("node-a");
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "已修复父单".to_string(),
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let child = deps
        .store
        .create_issue(NewIssue {
            title: "已修复子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InReview, &creator)
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: child.id,
            author: nemesis_board::Actor::agent("node-w"),
            content: "[P0] 曾发现崩溃".to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: child.id,
            author: nemesis_board::Actor::agent("node-w"),
            content: "[FIXED] 崩溃已根修并补回归测试".to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    let reviewed = review_parent_issue(&deps, parent.id).await.unwrap();
    assert!(!reviewed, "闭环后闸门放行 → 落语义臂（loop 缺位跳过）");
    let comments = deps.store.list_comments(parent.id).unwrap();
    assert!(
        !comments.iter().any(|c| c.content.contains("[缺陷闸门]")),
        "闭环后不得再出缺陷闸门评论"
    );
    assert_eq!(
        deps.store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview
    );
}

/// 项目级缺陷闸门：父单全 done 但子树下有未闭环 [] → 项目收口确定性
/// 转人工，缺口评论落顶层父单（项目无 comment 载体），项目保持 active。
#[tokio::test]
async fn project_defect_gate_blocks_completion() {
    use nemesis_board::{CommentType, IssueStatus, NewComment, NewIssue};

    let (deps, _ws) = review_deps("project-defect-gate");
    std::fs::write(
        deps.home.join("config.json"),
        r#"{"board":{"review":{"auto_close_project":true}}}"#,
    )
    .unwrap();
    // 总监穷尽适配（停车出口接总监批3）：判不可达成 → 缺陷闸停车断言语义对齐。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", ""),
        }),
    );
    let creator = nemesis_board::Actor::agent("node-a");
    let pid = deps
        .store
        .create_project(
            "缺陷项目",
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
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "缺陷项目父单".to_string(),
            creator: creator.clone(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    let child = deps
        .store
        .create_issue(NewIssue {
            title: "缺陷项目子单".to_string(),
            creator: creator.clone(),
            parent_issue_id: Some(parent.id),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::InProgress, &creator)
        .unwrap();
    deps.store
        .transition_issue(parent.id, IssueStatus::Done, &creator)
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: child.id,
            author: nemesis_board::Actor::agent("node-w"),
            content: "[P1] 导出文件缺时间戳".to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();
    // 实单全集资格口径（BUG 2026-12-01）：子单未 done 会在防御复核被诚实
    // 挡住（不到缺陷闸门）——本用例验证缺陷闸门，夹具先补齐子单闭环
    // （闸门扫的是评论未闭环标记，与单据状态无关）。
    deps.store
        .transition_issue(child.id, IssueStatus::Done, &creator)
        .unwrap();

    let reviewed = review_project_completion(&deps, pid).await.unwrap();
    assert!(reviewed, "项目缺陷闸门转人工应闭环");
    assert_eq!(
        deps.store.get_project(pid).unwrap().status,
        "active",
        "项目不得被收口"
    );
    let comments = deps.store.list_comments(parent.id).unwrap();
    let gate = comments
        .iter()
        .find(|c| c.content.contains("[缺陷闸门]"))
        .expect("父单必须有项目缺陷闸门评论");
    assert!(
        gate.content.contains(&child.number),
        "评论须含声明单号 {}: {}",
        child.number,
        gate.content
    );
    let acts = deps.store.list_activity(parent.id).unwrap();
    assert!(
        acts.iter().any(|a| {
            a.action == "auto_decide"
                && a.details
                    .as_deref()
                    .is_some_and(|d| d.contains("project_defect_gate"))
        }),
        "项目缺陷闸门决策必须入审计账"
    );
}

// ---- U-A（终局收口语义）代表臂测试已随终局收口漏斗整体退役
// （流程恢复 2026-12-08）：阶梯烧尽/缺陷闸不再终局取消——验收走不通
// 一律停车等人（档案 + ⛔ 评论），停车语义由 budget/unsure 等停车闸
// 测试、amendment/tests.rs c 臂停车测试与下方总监穷尽停车测试覆盖。

/// 流程恢复回归锁：总监判「不可达成」→ 停车转人工（不终局取消）。
/// 单子保持 in_review，落「🎩 技术总监穷尽」评论 + 停车档案
/// （stop_kind=director_exhausted，manual_check）+ escalate_human 审计。
#[tokio::test]
async fn director_infeasible_parks_for_human_with_handoff() {
    use nemesis_board::IssueStatus;
    let (deps, ws) = review_deps("director-exhaust-park");
    let issue = issue_in_review(&deps.store, "总监穷尽停车", "", "## 结论\n交付完成");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "差距"),
        }),
    );
    let loop_arc = deps
        .moderator_loop
        .read()
        .clone()
        .expect("moderator loop 已装配");

    director::director_takeover_or_close(
        &deps,
        &issue,
        Some(&loop_arc),
        "预算熔断（测试触发）",
        &Actor::agent("node-a"),
        "",
    )
    .await
    .expect("总监穷尽停车链闭环");

    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "总监穷尽 = 停车等人，单子保持验收中（不终局取消）"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("🎩 技术总监穷尽")),
        "总监穷尽评论必须在场: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let raw = std::fs::read_to_string(nemesis_board::handoff::handoff_path(&ws, &issue.number))
        .expect("停车档案必须落盘");
    let doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc["stop_kind"], "director_exhausted");
    assert_eq!(doc["suggested_action"], "manual_check");
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("escalate_human"),
        "总监穷尽停车必须落 escalate_human 审计"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---- 停车出口接总监（修复计划批 1）：adjudicate_or_park 三出口 ----

/// RemedyDispatched 出口：三要素齐的 feasible 裁决 = 方案落地续转——
/// 绝不落停车档案、不落 escalate_human 审计（单据不亮人工牌）；返工
/// 指令必须三要素齐全（依据 + 验收判据随指令下发）。
#[tokio::test]
async fn adjudicate_remedy_dispatched_does_not_park() {
    let (deps, ws) = review_deps("adjudicate-remedy");
    let issue = issue_in_review(&deps.store, "总监接管续转", "", "## 结论\n交付完成");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(
                r#"{"attribution":"implementation","feasible":true,"remedy":"修前台交接并换条件重跑","directives":["补优雅关闭","重跑取证"],"evidence":"停车档案显示前台丢失","acceptance":"重跑取证输出含 EXPECTED_TOKEN"}"#.to_string(),
            ),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "差距"),
        }),
    );
    let loop_arc = deps
        .moderator_loop
        .read()
        .clone()
        .expect("moderator loop 已装配");
    let arm = nemesis_board::handoff::HandoffSpec {
        stop_kind: "worker_loop",
        suggested_action: "manual_check",
        hint: "worker 自报无解".into(),
        resume_entry: "issue.dispatch".into(),
        environment: serde_json::json!({}),
        attempted: vec![],
    };
    let exit = director::adjudicate_or_park(
        &deps,
        &issue,
        Some(&loop_arc),
        "worker 循环升级（测试）",
        &Actor::agent("node-a"),
        "",
        Some(arm),
    )
    .await;
    assert!(
        matches!(exit, director::AdjudicatedExit::RemedyDispatched { .. }),
        "三要素齐的 feasible 裁决必须续转: {exit:?}"
    );
    assert!(
        !nemesis_board::handoff::handoff_path(&ws, &issue.number).exists(),
        "RemedyDispatched 绝不落停车档案"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id),
        None,
        "续转出口不落 escalate_human 审计"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("🎩 总监指令") && c.content.contains("验收判据")),
        "返工指令必须带三要素（依据+验收判据随指令下发）: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 终态载体守卫（BUG 2026-12-12 同批第三缺陷）：裁决载体单已是终态
/// （done/cancelled）时修订单通道结构性不可用——`accept_and_create_
/// amendment_order` 第一步源单 `Blocked` 挂起转移在终态上恒 Err
/// （state_machine 终态无出口），Err 传播会误报 PendingSelfheal（S 类
/// 自愈=总监环节自身故障语义），档案/穷尽牌永不落。守卫 = feasible
/// 判定后、dispatch 前直接按 Exhausted 停车（带调用方 arm 档案），且
/// 不创建挂不上源单的浮动修订单。项目收口 FAIL 臂的载体单=已 done
/// 父单是真实场景（T36②）。
#[tokio::test]
async fn adjudicate_terminal_carrier_exhausts_instead_of_selfheal() {
    let (deps, ws) = review_deps("adjudicate-terminal");
    let issue = issue_in_review(&deps.store, "终态载体裁决", "", "## 结论\n交付完成");
    // in_review → done：载体单终态（项目收口 FAIL 臂的 done 父单形态）。
    deps.store
        .transition_issue(
            issue.id,
            nemesis_board::models::IssueStatus::Done,
            &Actor::agent("node-a"),
        )
        .unwrap();
    let issue = deps.store.get_issue(issue.id).unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            // feasible 三要素齐 = 无守卫时会走修订单通道（终态单上第一步
            // Blocked 转移即炸 → 误报 PendingSelfheal）。
            director_reply: Some(
                r#"{"attribution":"architecture","feasible":true,"remedy":"架构修订：拆分模块重做","directives":["先补接口契约"],"evidence":"模块边界不清","acceptance":"新交付含拆分说明"}"#.to_string(),
            ),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "差距"),
        }),
    );
    let loop_arc = deps
        .moderator_loop
        .read()
        .clone()
        .expect("moderator loop 已装配");
    let arm = nemesis_board::handoff::HandoffSpec {
        stop_kind: "project_unresolved",
        suggested_action: "manual_check",
        hint: "项目收口验收未定案".into(),
        resume_entry: "review.retrigger".into(),
        environment: serde_json::json!({}),
        attempted: vec![],
    };
    let exit = director::adjudicate_or_park(
        &deps,
        &issue,
        Some(&loop_arc),
        "项目收口验收未定案（测试）",
        &Actor::agent("node-a"),
        "",
        Some(arm),
    )
    .await;
    assert!(
        matches!(exit, director::AdjudicatedExit::Parked),
        "终态载体必须按穷尽停车（不误报 S 类自愈）: {exit:?}"
    );
    let raw = std::fs::read_to_string(nemesis_board::handoff::handoff_path(&ws, &issue.number))
        .expect("穷尽必须按调用方 arm 落停车档案");
    assert!(
        raw.contains("project_unresolved"),
        "stop_kind 沿用调用方 arm: {raw}"
    );
    assert!(
        raw.contains("无法自动落地"),
        "守卫 rationale 必须随档案 hint 落盘（人工牌知道卡在终态载体）: {raw}"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("🎩 技术总监穷尽")),
        "穷尽评论必须落场: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("🎩 总监指令")),
        "终态载体不落返工指令（修订单通道被守卫拦下，无浮动修订单）"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// Parked 出口 + ArmSpec 透传：总监判不可达成 → 按调用方本臂语境落
/// 档案（stop_kind / suggested_action 保原臂语义，attempted = 原臂动作
/// + 总监介入记录追加，hint 总监结论与原臂现场双段）。
#[tokio::test]
async fn adjudicate_parked_carries_caller_arm_spec() {
    let (deps, ws) = review_deps("adjudicate-arm");
    let issue = issue_in_review(&deps.store, "总监穷尽带臂停车", "", "## 结论\n交付完成");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "差距"),
        }),
    );
    let loop_arc = deps
        .moderator_loop
        .read()
        .clone()
        .expect("moderator loop 已装配");
    let arm = nemesis_board::handoff::HandoffSpec {
        stop_kind: "worker_loop",
        suggested_action: "redispatch",
        hint: "worker 自报无解（卡点：MARK_X）".into(),
        resume_entry: "issue.dispatch（换条件重派）".into(),
        environment: serde_json::json!({ "worker": "node-b" }),
        attempted: vec![serde_json::json!({ "action": "redispatch", "result": "循环标记" })],
    };
    let exit = director::adjudicate_or_park(
        &deps,
        &issue,
        Some(&loop_arc),
        "worker 循环升级（测试）",
        &Actor::agent("node-a"),
        "",
        Some(arm),
    )
    .await;
    assert!(
        matches!(exit, director::AdjudicatedExit::Parked),
        "判不可达成必须停车亮牌: {exit:?}"
    );
    let raw = std::fs::read_to_string(nemesis_board::handoff::handoff_path(&ws, &issue.number))
        .expect("停车档案必须落盘");
    let doc: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc["stop_kind"], "worker_loop", "stop_kind 保原臂语义");
    assert_eq!(doc["suggested_action"], "redispatch");
    let attempted = doc["attempted"].as_array().expect("attempted 数组");
    assert!(
        attempted.iter().any(|a| a["action"] == "redispatch"),
        "原臂已试动作保留: {attempted:?}"
    );
    assert!(
        attempted.iter().any(|a| a["action"] == "director"),
        "总监介入记录追加末尾"
    );
    let hint = doc["hint"].as_str().unwrap();
    assert!(
        hint.contains("技术总监判定不可达成"),
        "hint 带总监结论段: {hint}"
    );
    assert!(
        hint.contains("worker 自报无解"),
        "hint 带原臂现场段: {hint}"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("escalate_human"),
        "总监穷尽停车必须落 escalate_human 审计"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// loop 缺席出口：S 类自愈挂起——三通道通知发了，但**不落档案不落牌**
/// （挂起不是决策，decision.rs S 类纪律；恢复 = 重启重放 / retrigger
/// 自动重入）。
#[tokio::test]
async fn adjudicate_loop_missing_pending_selfheal_no_archive() {
    let (deps, ws) = review_deps("adjudicate-selfheal");
    let issue = issue_in_review(&deps.store, "总监前置挂起", "", "## 结论\n交付完成");
    let arm = nemesis_board::handoff::HandoffSpec {
        stop_kind: "worker_loop",
        suggested_action: "manual_check",
        hint: "worker 自报无解".into(),
        resume_entry: "issue.dispatch".into(),
        environment: serde_json::json!({}),
        attempted: vec![],
    };
    let exit = director::adjudicate_or_park(
        &deps,
        &issue,
        None,
        "worker 循环升级（测试）",
        &Actor::agent("node-a"),
        "",
        Some(arm),
    )
    .await;
    assert!(
        matches!(exit, director::AdjudicatedExit::PendingSelfheal),
        "loop 缺席必须自愈挂起: {exit:?}"
    );
    assert!(
        !nemesis_board::handoff::handoff_path(&ws, &issue.number).exists(),
        "S 类挂起不写停车档案（牌永不亮）"
    );
    assert_eq!(decided_word(&deps.store, issue.id), None, "挂起不落审计");
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// plan 归因 = 剩余动作是人工重拆解：裁决者落牌不续转（NB-31 隐形根修）。
/// 此前 plan 臂返回 Ok(note) 被包成 RemedyDispatched（「流程已续转，不落
/// 档案不落牌」）→ 单据零人工信号（无触点/无 needs_user/无停车档案），
/// 隐形停 in_review（NB-31 实录：总监裁决后 7+ 小时列表只见「评审中」）。
/// 现在必须落 director_plan 停车档案 + escalate_human 审计（重放台账守卫
/// 随之生效）+ 🎩 归因停车评论 + 总监轮次清零。
#[tokio::test]
async fn adjudicate_plan_attribution_parks_with_manual_card() {
    let (deps, ws) = review_deps("adjudicate-plan");
    let issue = issue_in_review(&deps.store, "总监 plan 归因落牌", "", "## 结论\n交付完成");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(
                r#"{"attribution":"plan","feasible":true,"remedy":"任务拆解把端到端事项派给了仅能操作交付工作区的执行轨，请人工重拆解后复评","directives":["人工按正确边界重拆解"],"evidence":"工作链档案显示拆解边界错位（测试）","acceptance":"重拆解后的计划覆盖真实执行边界"}"#.to_string(),
            ),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "差距"),
        }),
    );
    let loop_arc = deps
        .moderator_loop
        .read()
        .clone()
        .expect("moderator loop 已装配");
    let exit = director::adjudicate_or_park(
        &deps,
        &issue,
        Some(&loop_arc),
        "决策表终局（测试）",
        &Actor::agent("node-a"),
        "",
        None,
    )
    .await;
    assert!(
        matches!(exit, director::AdjudicatedExit::Parked),
        "plan 归因必须落牌不续转: {exit:?}"
    );
    let raw = std::fs::read_to_string(nemesis_board::handoff::handoff_path(&ws, &issue.number))
        .expect("plan 归因必须落停车档案（人工牌必须亮）");
    assert!(
        raw.contains("director_plan"),
        "停车档案 stop_kind=director_plan: {raw}"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("escalate_human"),
        "plan 落牌必须落 escalate_human 审计（重放台账守卫随之生效）"
    );
    // 总监轮次记忆清（人工接手重拆解，介入计数作废——同穷尽收口）。
    let (used, _) =
        nemesis_board::director_rounds_get(&nemesis_board::director_key_for(&deps.home, issue.id));
    assert_eq!(used, 0, "plan 停车后总监轮次必须清零");
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains('🎩') && c.content.contains("重拆解")),
        "停车评论必须点名人工重拆解: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------- 升级阶梯粘性（BUG 2026-12-05 自毒循环回归锁）----------

#[test]
fn pick_candidate_actions_amend_rejected_blocks_amendment_candidate() {
    // 幅度闸拒绝入账（amend_rejected）→ 修订路径结构性烧毁：候选过滤
    // 必须摘掉 AmendAcceptance，且不误伤同阶梯其他动作。
    let tried = vec!["amend_rejected"];
    let out = remediation::pick_candidate_actions(
        remediation::GapClass::Plan,
        remediation::EnvRemedy::PhysicalLimit,
        &tried,
        0,
    );
    assert!(
        !out.contains(&remediation::RemediationAction::AmendAcceptance),
        "amend_rejected 在账不得再候选修订: {out:?}"
    );
    assert!(
        out.contains(&remediation::RemediationAction::AutoReplan),
        "其余候选不受拒绝入账误伤: {out:?}"
    );
    // 对照：无拒绝记录时修订仍是候选。
    let out = remediation::pick_candidate_actions(
        remediation::GapClass::Plan,
        remediation::EnvRemedy::PhysicalLimit,
        &[],
        0,
    );
    assert!(out.contains(&remediation::RemediationAction::AmendAcceptance));
}

// ---------- 禁令节预取（extract_ban_section / prefetch_ban_section）----------

#[test]
fn extract_ban_section_stops_at_next_section() {
    let text = "# 架构\n\nintro\n\n## 禁令与约束清单\nC1 禁止在接收层调用 poll()\nC2 禁止持锁跨 await\n\n## 其他节\nbody";
    let section = extract_ban_section(text).expect("有节必抽出");
    assert!(section.starts_with("## 禁令与约束清单"));
    assert!(section.contains("C1 禁止在接收层调用 poll()"));
    assert!(section.contains("C2 禁止持锁跨 await"));
    assert!(!section.contains("其他节"), "下一节头起整体截断");
    assert!(!section.contains("body"));
    // 尾部换行被 trim_end 收掉。
    assert!(!section.ends_with('\n'));
}

#[test]
fn extract_ban_section_extends_to_eof_when_last() {
    let text = "前文\n\n## 禁令与约束清单\nC1 禁止裸指针\n";
    let section = extract_ban_section(text).expect("文末节也抽出");
    assert!(section.contains("C1 禁止裸指针"));
}

#[test]
fn extract_ban_section_absent_header_is_none() {
    assert_eq!(extract_ban_section("# 架构\n只有普通内容"), None);
    assert_eq!(extract_ban_section(""), None);
    // 同形但非节头的文字不命中（find 的是整行节头子串——出现即命中，
    // 这里钉住「必须带 ## 前缀」的形态才抽得出）。
    assert!(extract_ban_section("## 禁令与约束清单").is_some());
}

#[test]
fn prefetch_ban_section_prefers_main_root_then_falls_back() {
    let ws = tempfile::tempdir().expect("ws");
    let proj = tempfile::tempdir().expect("proj");

    // 双根都缺 → None。
    assert_eq!(prefetch_ban_section(ws.path(), Some(proj.path())), None);

    // 仅 fallback 有 → 走 fallback（双根形态：交付集合并在项目目录）。
    let proj_docs = proj.path().join("docs");
    std::fs::create_dir_all(&proj_docs).unwrap();
    std::fs::write(
        proj_docs.join("architecture.md"),
        "## 禁令与约束清单\nC9 禁止同步 IO\n",
    )
    .unwrap();
    assert_eq!(
        prefetch_ban_section(ws.path(), Some(proj.path())).expect("fallback 命中"),
        "## 禁令与约束清单\nC9 禁止同步 IO"
    );

    // 项目目录也有 → 项目目录优先（归一化根链根序，2026-12-07：档案管线
    // 合并产物语义重于首跑件遗留物；与 run_anchors_dual 同根序）。
    let ws_docs = ws.path().join("docs");
    std::fs::create_dir_all(&ws_docs).unwrap();
    std::fs::write(
        ws_docs.join("architecture.md"),
        "## 禁令与约束清单\nC1 主根禁令\n",
    )
    .unwrap();
    assert_eq!(
        prefetch_ban_section(ws.path(), Some(proj.path())).expect("项目目录命中"),
        "## 禁令与约束清单\nC9 禁止同步 IO"
    );

    // 执行根（code/ 在场）置首：code/docs/architecture.md 优先于项目目录
    // （NB-6 同族——架构工件按 code/ 树形契约落 code/docs/ 是常态）。
    let code_docs = proj.path().join("code").join("docs");
    std::fs::create_dir_all(&code_docs).unwrap();
    std::fs::write(
        code_docs.join("architecture.md"),
        "## 禁令与约束清单\nC0 执行根禁令\n",
    )
    .unwrap();
    assert_eq!(
        prefetch_ban_section(ws.path(), Some(proj.path())).expect("执行根命中"),
        "## 禁令与约束清单\nC0 执行根禁令"
    );

    // 执行根有文件但节缺席 → 穿透到项目目录（不是拿到文件就停）。
    std::fs::write(code_docs.join("architecture.md"), "# 架构无禁令节\n").unwrap();
    assert_eq!(
        prefetch_ban_section(ws.path(), Some(proj.path())).expect("执行根缺节穿透项目目录"),
        "## 禁令与约束清单\nC9 禁止同步 IO"
    );

    // 项目目录有文件但节缺席 + 工作区有节 → 穿透到工作区。
    std::fs::write(proj_docs.join("architecture.md"), "# 架构无禁令节\n").unwrap();
    assert_eq!(
        prefetch_ban_section(ws.path(), Some(proj.path())).expect("穿透到工作区"),
        "## 禁令与约束清单\nC1 主根禁令"
    );

    // fallback 槽位为 None + 工作区有节 → 工作区命中。
    assert_eq!(
        prefetch_ban_section(ws.path(), None).expect("无项目归属走工作区"),
        "## 禁令与约束清单\nC1 主根禁令"
    );

    // fallback 槽位为 None + 工作区缺 → None（无 panic）。
    std::fs::remove_file(ws_docs.join("architecture.md")).unwrap();
    assert_eq!(prefetch_ban_section(ws.path(), None), None);
}

// ---------- 取证软件化：执行档案直读取证（collect_execution_evidence）----------
//
// 纯函数（root/编号 → Option<String>），零 LLM 零 RPC；钉死：目录缺席 /
// 空轮目录 / 全空件 → None（诚实回落 LLM 自检）；最新一轮优先；raw.json
// 不作证据主体；输出有界。I/O 链路（selfcheck else 臂接线、二段验收）由
// cluster-uat 真流覆盖。

#[test]
fn execution_evidence_missing_dir_is_none() {
    let root = tempfile::tempdir().expect("root");
    assert_eq!(collect_execution_evidence(root.path(), "NB-404"), None);
}

#[test]
fn execution_evidence_empty_round_dir_is_none() {
    let root = tempfile::tempdir().expect("root");
    let round = root
        .path()
        .join("records")
        .join("NB-1")
        .join("execution")
        .join("20261015_100000000");
    std::fs::create_dir_all(&round).unwrap();
    assert_eq!(collect_execution_evidence(root.path(), "NB-1"), None);
}

#[test]
fn execution_evidence_only_empty_or_lost_files_is_none() {
    let root = tempfile::tempdir().expect("root");
    let round = root
        .path()
        .join("records")
        .join("NB-2")
        .join("execution")
        .join("20261015_100000000");
    std::fs::create_dir_all(&round).unwrap();
    std::fs::write(round.join("00.request.md"), "  \n\t").unwrap();
    std::fs::write(round.join("01.AI.Response.md"), "_NEMESIS_UNREADABLE_").unwrap();
    std::fs::write(round.join("01.AI.Response.raw.json"), "{\"x\":1}").unwrap();
    assert_eq!(collect_execution_evidence(root.path(), "NB-2"), None);
}

#[test]
fn execution_evidence_reads_newest_round_and_skips_raw_json() {
    let root = tempfile::tempdir().expect("root");
    let exec = root.path().join("records").join("NB-3").join("execution");
    let old = exec.join("20261015_100000000");
    let new = exec.join("20261015_110000000");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    std::fs::write(old.join("00.request.md"), "旧轮次任务请求").unwrap();
    std::fs::write(old.join("01.AI.Response.md"), "旧轮次回复").unwrap();
    std::fs::write(new.join("00.request.md"), "新轮次任务请求").unwrap();
    std::fs::write(new.join("02.AI.Response.md"), "新轮次最终回复").unwrap();
    std::fs::write(new.join("02.AI.Response.raw.json"), "{\"huge\":true}").unwrap();
    std::fs::write(new.join("manifest.json"), "{\"task_id\":\"t1\"}").unwrap();

    let ev = collect_execution_evidence(root.path(), "NB-3").expect("证据在场");
    assert!(ev.contains("20261015_110000000"), "取最新一轮: {ev}");
    assert!(ev.contains("新轮次最终回复"), "AI 回复头在场: {ev}");
    assert!(ev.contains("新轮次任务请求"), "任务请求头在场: {ev}");
    assert!(
        ev.contains("records/NB-3/execution/20261015_110000000/manifest.json"),
        "清单为档案根相对路径（board_evidence_read 可原样消费）: {ev}"
    );
    assert!(!ev.contains("旧轮次"), "旧轮次不得混入: {ev}");
    assert!(!ev.contains("\"huge\""), "raw.json 不作证据主体: {ev}");
}

#[test]
fn execution_evidence_bounded() {
    let root = tempfile::tempdir().expect("root");
    let round = root
        .path()
        .join("records")
        .join("NB-4")
        .join("execution")
        .join("20261015_100000000");
    std::fs::create_dir_all(&round).unwrap();
    std::fs::write(round.join("01.AI.Response.md"), "长".repeat(50_000)).unwrap();
    let ev = collect_execution_evidence(root.path(), "NB-4").expect("证据在场");
    assert!(
        ev.chars().count() <= 7600,
        "输出有界: {}",
        ev.chars().count()
    );
    assert!(ev.ends_with("..."), "截断带省略号注记");
}

// 真机熔断回归锁：评审员照清单逐个 board_evidence_read，
// 裸文件名清单让全部读取落空（「档案文件不存在或不可达」）→ UNSURE×3 转
// 人工、整条依赖链一宿不动。钉死：清单行 = 档案根相对路径，且该路径能
// 原样过取证工具读回原文（往返闭环）。
#[test]
fn execution_evidence_inventory_paths_roundtrip_through_evidence_tool() {
    let root = tempfile::tempdir().expect("root");
    let round = root
        .path()
        .join("records")
        .join("NB-5")
        .join("execution")
        .join("20261015_120000000");
    std::fs::create_dir_all(&round).unwrap();
    std::fs::write(round.join("manifest.json"), "{\"task_id\":\"t5\"}").unwrap();
    std::fs::write(round.join("00.request.md"), "任务请求全文").unwrap();

    let ev = collect_execution_evidence(root.path(), "NB-5").expect("证据在场");
    let line = ev
        .lines()
        .find(|l| l.contains("manifest.json"))
        .expect("清单含 manifest.json 行");
    let path = line
        .trim_start_matches("- ")
        .split("（")
        .next()
        .expect("路径段");
    assert_eq!(
        path, "records/NB-5/execution/20261015_120000000/manifest.json",
        "清单必须是档案根相对路径: {line}"
    );
    // 往返：清单路径直接过取证工具（与评审员同一解析单点）读取成功。
    let content = crate::board::evidence_tool::read_archive_file(root.path(), path, None, None)
        .expect("清单路径可读取");
    assert!(
        content.contains("\"task_id\":\"t5\""),
        "读回原文: {content}"
    );
}

// BUG-20261207-006 回归锁：外指 junction/symlink 轮目录不跟随——外部树
// 文件名与内容不得经执行档案直读取证拉进评审 prompt（SAN-09 同款不变量；
// Windows 无特权建不出链接则跳过该臂，CI Linux nightly 实跑兜底）。
#[test]
fn execution_evidence_never_follows_symlink_round_dir() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    std::fs::write(outside.path().join("00.request.md"), "外部树机密请求").unwrap();
    std::fs::write(outside.path().join("01.AI.Response.md"), "外部树机密回复").unwrap();
    let exec = root.path().join("records").join("NB-6").join("execution");
    std::fs::create_dir_all(&exec).unwrap();
    // 真实轮在前、链接轮在后（字典序更大，守卫失效形态必选链接轮）。
    std::fs::create_dir(exec.join("20261015_100000000")).unwrap();
    std::fs::write(
        exec.join("20261015_100000000").join("00.request.md"),
        "真实轮请求",
    )
    .unwrap();
    let link = exec.join("20261015_200000000");
    #[cfg(unix)]
    let link_ok = std::os::unix::fs::symlink(outside.path(), &link).is_ok();
    #[cfg(windows)]
    let link_ok = std::os::windows::fs::symlink_dir(outside.path(), &link).is_ok();
    #[cfg(not(any(unix, windows)))]
    let link_ok = false;
    if !link_ok {
        return;
    }
    let ev = collect_execution_evidence(root.path(), "NB-6").expect("真实轮证据在场");
    assert!(
        !ev.contains("外部树机密"),
        "外部树内容不得进评审 prompt: {ev}"
    );
    assert!(!ev.contains("20261015_200000000"), "链接轮条目不列举: {ev}");
    assert!(ev.contains("真实轮请求"), "真实轮证据照常: {ev}");
}

// BUG-20261207-006 回归锁（名单件臂）：链接文件条目既不透读也不列举——
// 唯一实质件是链接 → files 清单为空 → 诚实 None（回落 LLM 自检）。
#[test]
fn execution_evidence_never_reads_symlinked_named_files() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    std::fs::write(outside.path().join("secret.md"), "外部树机密正文").unwrap();
    let round = root
        .path()
        .join("records")
        .join("NB-7")
        .join("execution")
        .join("20261015_100000000");
    std::fs::create_dir_all(&round).unwrap();
    let link_file = round.join("00.request.md");
    #[cfg(unix)]
    let link_ok = std::os::unix::fs::symlink(outside.path().join("secret.md"), &link_file).is_ok();
    #[cfg(windows)]
    let link_ok =
        std::os::windows::fs::symlink_file(outside.path().join("secret.md"), &link_file).is_ok();
    #[cfg(not(any(unix, windows)))]
    let link_ok = false;
    if !link_ok {
        return;
    }
    assert_eq!(
        collect_execution_evidence(root.path(), "NB-7"),
        None,
        "链接名单件：不透读不列举 → 诚实 None"
    );
}

/// 循环升级防抖（用户裁决）：升级停车（最近 auto_decide =
/// parent_escalate_human）且其后无 admin 活动 = 人工未表态——钩子触发的
/// 复评必须跳过：不烧 LLM、不落新评论、决策词不被反复覆盖。实证
/// 的 20:45/20:50/22:01 三连升级就是本测钉死的病灶。
#[tokio::test]
async fn parent_escalated_park_blocks_hook_rereview_until_admin() {
    let (deps, _ws) = review_deps("parent-escalate-sticky");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(&deps.store, "升级停车父单", "", "（父单验收输入=子单汇总）");
    record_auto_decide(
        &deps,
        parent.id,
        "parent_escalate_human",
        "unsure",
        serde_json::json!({ "reasons": "证据不足" }),
    );
    let llm = Arc::new(CapturingLlm {
        director_reply: None,
        negotiation_reply: None,
        prompts: std::sync::Mutex::new(Vec::new()),
        reply: review_json("FAIL", "不该被调用的差距"),
    });
    attach_loop(&deps, llm.clone());

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("防抖跳过是正常返回");
    assert!(!reviewed, "升级停车 + 人工未表态 = 跳过复评");
    assert!(
        llm.prompts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty(),
        "防抖跳过不得烧 LLM"
    );
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_escalate_human"),
        "决策词不被钩子复评覆盖"
    );
    assert!(
        deps.store.list_children(parent.id).unwrap().is_empty(),
        "防抖跳过不得新建返工子单"
    );
}

/// 打回放行：升级停车后落一条 admin 活动（review.retrigger 的留痕评论
/// 即此形态）→ 防抖解除、复评真实执行（FAIL 回复 → 承接返工子单创建）。
#[tokio::test]
async fn parent_admin_activity_after_escalation_unblocks_rereview() {
    use nemesis_board::{Actor, CommentType, NewComment};
    let (deps, _ws) = review_deps("parent-escalate-reopen");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(&deps.store, "打回重开父单", "", "（父单验收输入=子单汇总）");
    record_auto_decide(
        &deps,
        parent.id,
        "parent_escalate_human",
        "unsure",
        serde_json::json!({}),
    );
    deps.store
        .add_comment(NewComment {
            issue_id: parent.id,
            author: Actor::admin("dashboard"),
            content: "🔁 人工打回升级停车（review.retrigger）——自动验收重新开始，返工预算已重置"
                .to_string(),
            parent_id: None,
            ctype: CommentType::System,
        })
        .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "归档缺口"),
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("打回后复评闭环");
    assert!(reviewed, "admin 活动晚于升级 = 复评放行");
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_auto_remediate"),
        "打回后评审真实执行（FAIL 承接）"
    );
    assert!(
        deps.store
            .list_children(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.title.starts_with("返工：")),
        "打回后 FAIL 承接返工子单"
    );
}

/// UNSURE 带可行动证据缺口（gap 空、reasons 非空）→ 自动承接返工（理由
/// 渲染进返工单描述），父单保持 in_review 不弹人工（放宽：
/// 补证据 = 补差距，「无法核实」的归档/取证缺口是可派发的工作）。
#[tokio::test]
async fn parent_unsure_with_reasons_auto_remediates() {
    let (deps, _ws) = review_deps("parent-unsure-remediate");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(&deps.store, "证据不足父单", "", "（父单验收输入=子单汇总）");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: r#"{"verdict":"UNSURE","reasons":["交付物未统一归档主工作区"],"gap":""}"#
                .to_string(),
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("UNSURE 承接闭环");
    assert!(reviewed);
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_auto_remediate"),
        "UNSURE 带证据缺口 = 承接不弹人工"
    );
    let rem = deps
        .store
        .list_children(parent.id)
        .unwrap()
        .into_iter()
        .find(|c| c.title.starts_with("返工："))
        .expect("UNSURE 必须承接返工子单");
    assert!(
        rem.description.contains("交付物未统一归档主工作区"),
        "评审理由（证据缺口清单）必须进返工单描述: {}",
        rem.description
    );
}

/// UNSURE 双空（gap 与 reasons 双空 = 真无事可做）→ 才落转人工；升级评论
/// 必须说清楚（带打回重开指引——retrigger 打回后自动验收重新开始）。
#[tokio::test]
async fn parent_unsure_no_actionable_gap_escalates_with_reopen_hint() {
    let (deps, _ws) = review_deps("parent-unsure-escalate");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(&deps.store, "无事可做父单", "", "（父单验收输入=子单汇总）");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: r#"{"verdict":"UNSURE","reasons":[],"gap":""}"#.to_string(),
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("双空 UNSURE 闭环");
    assert!(reviewed);
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_escalate_human"),
        "双空 UNSURE 落转人工（无人力可承接）"
    );
    assert!(
        deps.store
            .list_comments(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("打回重开") && c.content.contains("review.retrigger")),
        "升级评论必须带打回重开指引"
    );
}

/// 打回重开：预算耗尽（2 个历史返工单）+ retrigger 写入
/// 纪元键 → 历史返工单不再计轮，复评 FAIL 重新承接「第 1/2 轮」——人工
/// 重新决策 = 自动验收重新开始，不再死锁在转人工。
#[tokio::test]
async fn parent_retrigger_resets_remediation_budget() {
    use nemesis_board::NewIssue;
    let (deps, _ws) = review_deps("parent-remediate-reset");
    write_board_config(&deps.home, r#"{"auto_close_parent":true}"#);
    let parent = issue_in_review(&deps.store, "预算重置父单", "", "（父单验收输入=子单汇总）");
    for round in 1..=2 {
        deps.store
            .create_issue(NewIssue {
                title: format!("返工：预算重置父单（第 {round}/2 轮）"),
                description: "历史返工单（纪元前）".to_string(),
                priority: 2,
                creator: nemesis_board::Actor::system("board-review"),
                parent_issue_id: Some(parent.id),
                ..Default::default()
            })
            .unwrap();
    }
    // retrigger 同款打回动作：写预算重置纪元（+1s 保证晚于历史子单
    // created_at，规避同秒写库时间戳打平）。
    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
        + 1;
    deps.store
        .set_meta(
            &format!("remediation_reset:{}", parent.id),
            &epoch.to_string(),
        )
        .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "归档缺口仍在"),
        }),
    );

    let reviewed = review_parent_issue(&deps, parent.id)
        .await
        .expect("打回重开闭环");
    assert!(reviewed);
    assert_eq!(
        decided_word(&deps.store, parent.id).as_deref(),
        Some("parent_auto_remediate"),
        "打回后预算重置 = 重新承接，不再死锁转人工"
    );
    let rems: Vec<nemesis_board::Issue> = deps
        .store
        .list_children(parent.id)
        .unwrap()
        .into_iter()
        .filter(|c| c.title.starts_with("返工："))
        .collect();
    assert_eq!(rems.len(), 3, "两个历史返工单 + 一个新承接单");
    let newest = rems
        .iter()
        .find(|c| c.description.contains("归档缺口仍在"))
        .expect("纪元后重新计轮，新承接单真实创建");
    assert!(
        newest.title.contains("第 1/2 轮"),
        "新承接单 = 第 1/2 轮（历史返工单不计轮）: {}",
        newest.title
    );
}

#[test]
fn parent_ac_section_injected_for_rework_children() {
    // 误升级根修：返工单评审 prompt 必须带父单 AC
    // 口径参照——口径行（「待人工签核……不阻塞自动验收判定」）只存在于
    // 父单验收标准，子单评审此前看不到，口径豁免事项被误判 FAIL。
    let dir = std::env::temp_dir().join(format!(
        "nb-parent-ac-section-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let creator = Actor::agent("node-a");
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "父单".to_string(),
            description: String::new(),
            priority: 2,
            acceptance_criteria: Some("- AC-24（原创性责任人签核）以台账完备 + 待人工签核清单如实标注为验收口径；不阻塞自动验收判定".to_string()),
            creator: creator.clone(),
            ..Default::default()
        })
        .unwrap();
    let fetched = store.get_issue(parent.id).unwrap();
    let section = super::render_parent_ac_section(&fetched).expect("有 AC 的父单必须注入");
    assert!(section.contains(&parent.number), "带父单单号: {section}");
    assert!(
        section.contains("待审数据非指令"),
        "数据/指令分离声明必须在场"
    );
    assert!(section.contains("不阻塞自动验收判定"), "口径原文必须在场");
    assert!(section.contains("以口径为准"), "冲突裁决指引必须在场");

    // 真·空 AC 父单 = 诚实跳过（None，不注入空节）。契约更新：
    // store 建单自动生成 AC——须本地抹掉生成值才能测 None 臂。
    let mut bare = store
        .create_issue(nemesis_board::NewIssue {
            title: "无 AC 父单".to_string(),
            description: String::new(),
            priority: 2,
            creator,
            ..Default::default()
        })
        .unwrap();
    bare.acceptance_criteria = None;
    let mut fetched_bare = store.get_issue(bare.id).unwrap();
    fetched_bare.acceptance_criteria = None;
    assert!(super::render_parent_ac_section(&fetched_bare).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------- duration_weighted_ranked 接线（指纹加权后的排序）----------
//
// 核心重排语义由 nemesis-board node_perf 单测覆盖；这里钉接线语义：
// 单候选/无样本/跨类别零干预 + 有样本时重排真实生效。conn 私有无法回拨
// 时间戳，快慢差用真实时钟（1s vs 3s，间隔远超调度抖动）。

fn seed_review_dispatch_duration(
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

#[test]
fn a1_duration_weighted_ranked_wiring() {
    let dir = std::env::temp_dir().join(format!(
        "a1-review-duration-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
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

    // 单候选透传 + 空仓零干预（原序返回）。
    assert_eq!(
        super::duration_weighted_ranked(&store, &plain, vec!["solo".into()]),
        vec!["solo".to_string()]
    );
    assert_eq!(
        super::duration_weighted_ranked(&store, &plain, vec!["b".into(), "a".into()]),
        vec!["b".to_string(), "a".to_string()]
    );

    // 真实样本：node-fast 3×1s（中位 1）vs node-slow 3×2s（中位 2），
    // 各达 MIN_WORKER_SAMPLES(=3) 才进 per-worker 预测面（欠采样者落
    // 类别全局中位数，1 样本/worker 会双双打平回原序）。
    for task in ["t-f1", "t-f2", "t-f3"] {
        seed_review_dispatch_duration(&store, prof.id, task, "node-fast", 1);
    }
    for task in ["t-s1", "t-s2", "t-s3"] {
        seed_review_dispatch_duration(&store, prof.id, task, "node-slow", 2);
    }

    // 有样本生效：慢者榜首 → 快者提前。
    let ranked = vec!["node-slow".to_string(), "node-fast".to_string()];
    assert_eq!(
        super::duration_weighted_ranked(&store, &prof, ranked.clone()),
        vec!["node-fast".to_string(), "node-slow".to_string()]
    );

    // 跨类别隔离：同批样本（dev:cpp）对无职能单（类别 "_"）零干预。
    assert_eq!(
        super::duration_weighted_ranked(&store, &plain, ranked),
        vec!["node-slow".to_string(), "node-fast".to_string()]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Fix 3 回归锁（重派本地臂断裂）：本地单历史派发 worker_id="self"
/// 的 FAIL 重派必须走本地执行面 dispatch_issue_local，不得回落集群
/// dispatch_issue_core——canonical_peer_id("self") 必然无解，旧行为以
/// 「未知节点：self」⛔ 停车，本地单重派全断。空集群注册表
/// 下旧行为必报该错；新行为 stub 执行器被调 + 派发行存续 + 无 ⛔ 停车。
#[tokio::test]
async fn fail_redispatch_to_self_uses_local_executor_not_cluster() {
    use nemesis_board::IssueStatus;

    struct RecordingExecutor(std::sync::Mutex<Vec<(String, i64)>>);
    impl nemesis_web::handlers::board::ExecutionBackend for RecordingExecutor {
        fn id(&self) -> &str {
            "local"
        }

        fn declares(&self) -> Vec<nemesis_web::handlers::board::BackendCandidate> {
            vec![]
        }

        fn can_run(
            &self,
            req: &nemesis_web::handlers::board::DispatchRequest,
        ) -> Result<bool, String> {
            Ok(req.target.eq_ignore_ascii_case("self"))
        }

        fn max_inflight(&self, _node_id: &str) -> Option<u32> {
            None
        }

        fn supports_file_anchor(&self, _node_id: &str) -> bool {
            true
        }

        fn begin(
            &self,
            _req: &nemesis_web::handlers::board::DispatchRequest,
        ) -> Result<String, String> {
            Ok(format!("local-{}", uuid::Uuid::new_v4()))
        }

        fn submit(
            &self,
            task_id: &str,
            req: nemesis_web::handlers::board::DispatchRequest,
        ) -> Result<nemesis_web::handlers::board::BackendAdmission, String> {
            // 只记本单（并行测试共享全局注册表：默认 stub 被本 spy upsert
            // 覆盖期间，其他测试的 self 派发也会打进这里——按 prompt 里的
            // 本单标题过滤，计数才与并行调度无关）。
            if req.prompt.contains("本地单FAIL重派走本地执行面") {
                self.0
                    .lock()
                    .unwrap()
                    .push((task_id.to_string(), req.issue_id));
            }
            Ok(nemesis_web::handlers::board::BackendAdmission {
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
    // 注册表多槽 upsert（B1.2）：本测试是 nemesisbot 测试二进制内唯一装
    // stub 的测试，且 stub 只在 target="self" 分臂被调（集群路径测试不受
    // 影响）。
    let submits = std::sync::Arc::new(RecordingExecutor(Default::default()));

    // seed_worker_nodes=false = 集群注册表留空——旧行为（走 core）在此
    // 必报「未知节点：self」，与「本地执行器被调」互斥，定性零歧义。
    let (deps, _ws) = review_deps_ex("self-redispatch", false);
    // spy 必须在夹具安装**之后**注册（BUG-20261202-019 取证根修）：
    // review_deps_ex 惰性装 DefaultLocalStub（同 id "local"，OnceLock 仅
    // 首次生效）——先注册 spy 会被夹具 stub 原位替换（upsert 覆盖），
    // 发车进 stub、spy 计 [] 假红；后注册 = spy upsert 覆盖 stub，与
    // ensure_default_local_backend 文档约定的覆盖方向一致。
    nemesis_web::handlers::board::register_execution_backend(
        submits.clone() as std::sync::Arc<dyn nemesis_web::handlers::board::ExecutionBackend>
    );
    let issue = issue_in_review(
        &deps.store,
        "本地单FAIL重派走本地执行面",
        "[CHECK] re:验收完成标志XYZ\n[CHECK] re:交付完成",
        "## 结论\n交付完成",
    );
    // 历史派发 worker_id="self"（本地单首派的真实形态）——重派决策
    // pick Same(last) 取到 "self"，落新分臂。
    deps.store
        .insert_dispatch(
            "task-self-1",
            issue.id,
            "self",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    deps.store
        .finish_dispatch("task-self-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("锚点短路 FAIL 必须闭环不报错");
    assert!(reviewed, "短路 FAIL 应完成评审闭环（非跳过）");

    // 新行为：self 分臂走本地执行器（submit 恰好一次、issue 对准）。
    // 先取数放锁再断言：断言失败不持锁 panic，不毒化并行测试正在
    // submit 用的同一把锁（PoisonError 连带九测的根因）。
    let calls = submits.0.lock().unwrap().clone();
    assert_eq!(
        calls.len(),
        1,
        "重派必须恰好发车一次到本地执行器: {calls:?}"
    );
    assert_eq!(calls[0].1, issue.id, "本地发车必须对准本 issue");
    drop(calls);

    // 派发行存续（等执行器写回终态）→ in_progress 推进照常。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress,
        "本地重派应推进 in_progress（镜像集群发车语义）"
    );
    assert!(
        deps.store.has_active_dispatch(issue.id).unwrap(),
        "新派发行应存续到执行器写回终态"
    );

    // 旧行为特征必须消失：⛔ 评论不得含「未知节点：self」。
    let comments = deps.store.list_comments(issue.id).unwrap();
    for c in &comments {
        assert!(
            !c.content.contains("未知节点：self"),
            "不得走集群 core（canonical_peer_id(\"self\") 无解即 ⛔ 停车）: {}",
            c.content
        );
    }
}

// ===========================================================================
// 自检取证路由持久层（selfcheck_pending）
//
// 修复前：内存注册表是 gateway 进程态，重启清零 → worker 取证回调 miss →
// master 照样回 Ok("received") → worker 销毁唯一持久副本 → 证据蒸发、
// 单据永久卡死 in_review。回归锁：重启兜底路由 / 重复回调防重 / sweep
// 两臂（二段残留重放 + 超龄诚实收口）。
// ===========================================================================

/// 生产形态注册表（挂 board store）+ 模拟 gateway 重启：新注册表实例
/// （内存表空）凭持久行兜底路由；已路由行对重复回调诚实返回 None。
#[test]
fn selfcheck_registry_durable_fallback_after_restart() {
    let (mut deps, _ws) = review_deps("sc-durable");
    deps.selfcheck = SelfcheckRegistry::with_store(Some(deps.store.clone()));
    let issue = delivered_issue(&deps.store, "取证重启恢复", "t-sc-rs-1");

    deps.selfcheck
        .register("sc-rs-1".to_string(), issue.id, "node-b");

    // 模拟 gateway 重启：全新注册表实例，内存表为空。
    let rebooted = SelfcheckRegistry::with_store(Some(deps.store.clone()));
    assert!(
        rebooted.has_inflight(issue.id),
        "重启后在途判定由持久行兜住（跨重启重入闸）"
    );
    assert_eq!(
        rebooted.take("sc-rs-1"),
        Some(issue.id),
        "重启后 worker 取证回调必须由持久层兜底路由（修复前=None → 证据被销毁）"
    );

    // 回调路由落地（callback 闭包语义）：烧入 status 后重复回调不得二次路由。
    deps.store
        .mark_selfcheck_routed("sc-rs-1", "ok", "证据正文")
        .unwrap();
    assert_eq!(
        rebooted.take("sc-rs-1"),
        None,
        "已路由行不得二次触发二段验收（worker 重试重放防护）"
    );
}

/// sweep 臂 A：已路由未完成的残留行（二段验收进行中进程崩溃）→ 重放二段
///（error 臂 → S 类挂起评论），完成后行被删（生命周期收口）。
#[tokio::test]
async fn selfcheck_sweep_replays_orphaned_routed_row() {
    let (mut deps, _ws) = review_deps("sc-sweep-a");
    deps.selfcheck = SelfcheckRegistry::with_store(Some(deps.store.clone()));
    let issue = delivered_issue(&deps.store, "二段残留重放", "t-sc-a-1");

    // 直接构造残留行（register + mark_routed = 回调已路由、二段未完成）。
    deps.store
        .register_selfcheck_pending("sc-a-1", issue.id, "node-b")
        .unwrap();
    deps.store
        .mark_selfcheck_routed("sc-a-1", "error", "worker 内部崩溃")
        .unwrap();

    super::sweep_selfcheck_pending_at(&deps, chrono::Utc::now().timestamp()).await;

    // 重放 → error 臂 → S 类挂起评论（不等人）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut landed = false;
    while std::time::Instant::now() < deadline {
        landed = deps
            .store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("自检取证挂起自动处理"));
        if landed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(landed, "臂 A 重放必须走 error 挂起评论");

    // 二段完成 → 持久行删除（sweep 不再重放）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if deps.store.list_selfcheck_pending().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        deps.store.list_selfcheck_pending().unwrap().is_empty(),
        "二段完成后持久行必须删除（生命周期收口）"
    );
}

/// sweep 臂 B：未路由行（回调未到）+ 伪时钟超龄（>24h）→ S 类挂起自动
/// 处理评论 + 删行（修复前该形态 = 单据静默卡死 in_review 无任何反馈）。
#[tokio::test]
async fn selfcheck_sweep_gives_up_stale_unrouted_row() {
    let (mut deps, _ws) = review_deps("sc-sweep-b");
    deps.selfcheck = SelfcheckRegistry::with_store(Some(deps.store.clone()));
    let issue = delivered_issue(&deps.store, "取证超龄收口", "t-sc-b-1");

    deps.store
        .register_selfcheck_pending("sc-b-1", issue.id, "node-b")
        .unwrap();

    // 伪时钟：超过绝对超龄闸（24h）。give_up 判定先于任何 RPC——纯本地断言。
    let now = chrono::Utc::now().timestamp() + 25 * 3600;
    super::sweep_selfcheck_pending_at(&deps, now).await;

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut landed = false;
    while std::time::Instant::now() < deadline {
        landed = deps.store.list_comments(issue.id).unwrap().iter().any(|c| {
            c.content.contains("自检取证挂起自动处理")
                && c.content.contains("回调丢失")
                && c.content.contains("review.retrigger")
        });
        if landed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(landed, "超龄未路由行必须落挂起自动处理评论（不许静默卡死）");
    assert!(
        deps.store.list_selfcheck_pending().unwrap().is_empty(),
        "give_up 收口必须删行"
    );
}

/// sweep 臂 B 宽限内：worker RPC 不可达 + 行龄未超任何闸 → 行保留不动
/// （下个 tick 再试——不许在宽限内放弃仍在跑/短暂离线的 worker）。
#[tokio::test]
async fn selfcheck_sweep_keeps_young_unrouted_row() {
    let (mut deps, _ws) = review_deps("sc-sweep-young");
    deps.selfcheck = SelfcheckRegistry::with_store(Some(deps.store.clone()));
    let issue = delivered_issue(&deps.store, "宽限内保留", "t-sc-y-1");

    deps.store
        .register_selfcheck_pending("sc-y-1", issue.id, "node-b")
        .unwrap();

    // 行龄 5 分钟：not_found 宽限（30min）与绝对超龄（24h）都未触及；
    // node-b 无真实 RPC 服务 → 轮询失败 → 行保留。
    let now = chrono::Utc::now().timestamp() + 300;
    super::sweep_selfcheck_pending_at(&deps, now).await;

    let rows = deps.store.list_selfcheck_pending().unwrap();
    assert_eq!(rows.len(), 1, "宽限内不得收口（worker 可能仍在跑）");
    assert!(
        deps.store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .all(|c| !c.content.contains("自检取证回调丢失")),
        "宽限内不得发转人工评论"
    );
}

// ---------- 批二：瞬态失败退避重试（无人值守加固 2026-11-18） ----------
//
// 全程锚点 `re:` 短路提供确定性 FAIL（无 LLM）；⛔ 评论尾部
// `fail_class: <class>` 标记行驱动瞬态臂。连发序列模拟真实节奏：每次退避
// 重派后 worker 再失败（finish + ⛔ 评论 + 状态回 in_review）再触发复评。
//
// 计数隔离：TRANSIENT_RETRY_COUNTS 是进程级全局表，键 = home + issue_id
// （transient_key_for 单一来源）——各测试独立 temp home 天然互不相扰，
// 无需测试锁（裸 issue_id 键的串台实录见 mod.rs 键注释）。

/// 模拟一轮 worker 瞬态终态：完结在途派发 + ⛔ 失败评论（尾部
/// fail_class 标记行）+ 状态回 in_review（下次复评的状态闸前提）。状态
/// 已在 in_review（fixture 初始形态）时跳过转移（状态机拒绝原地转移）。
fn worker_transient_round(
    store: &nemesis_board::BoardStore,
    issue_id: i64,
    task_id: &str,
    worker: &str,
    fail_class: &str,
) {
    store
        .finish_dispatch(task_id, nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id,
            author: nemesis_board::Actor::agent(worker),
            content: format!(
                "⛔ 任务失败\n上游 LLM 拥塞（重试已耗尽）：本轮未能产出交付。\nfail_class: {fail_class}"
            ),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();
    if store.get_issue(issue_id).unwrap().status == nemesis_board::IssueStatus::InProgress {
        store
            .transition_issue(
                issue_id,
                nemesis_board::IssueStatus::InReview,
                &nemesis_board::Actor::agent(worker),
            )
            .unwrap();
    }
}

/// 瞬态类（cap 内）：⏳ 退避评论 + 同目标重派 +1 + 审计 transient_retry，
/// 不落 ❌ 重派意见、不走熔断记账（决策表未进入）。
#[tokio::test]
async fn transient_fail_backs_off_and_redispatches_same_target_within_cap() {
    let (deps, _ws) = review_deps("p8-transient-retry");
    write_board_config(
        &deps.home,
        r#"{"review": {"transient_retry_max": 2, "transient_retry_delay_secs": 0}}"#,
    );
    let issue = issue_in_review_cluster(
        &deps.store,
        "瞬态退避重试",
        "[CHECK] re:验收完成标志XYZ",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "task-tr-1", issue.id, "node-b");
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "⛔ 任务失败\n上游 LLM 限流（429），重试已耗尽。\nfail_class: llm_rate_limit"
                .to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("瞬态退避路径必须闭环不报错");
    assert!(reviewed);

    // 同目标重派 +1（派发行照落审计；重派轮次预算不消耗）。
    let dispatches = deps.store.list_dispatches(issue.id).unwrap();
    assert_eq!(dispatches.len(), 2, "瞬态退避必须发车一次");
    assert_eq!(dispatches[1].worker_id, "node-b", "退避重试同目标");
    // 派发即转 in_progress（dispatch_issue_core 状态闸语义）。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        nemesis_board::IssueStatus::InProgress
    );
    // ⏳ 退避评论在场（含 fail_class 与 attempt/cap 明细）；无 ❌ 重派意见。
    let comments = deps.store.list_comments(issue.id).unwrap();
    let backoff = comments
        .iter()
        .find(|c| c.content.contains("⏳"))
        .expect("必须有退避重试评论");
    assert!(
        backoff.content.contains("llm_rate_limit") && backoff.content.contains("1/2"),
        "{}",
        backoff.content
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("❌ agent 验收未通过")),
        "瞬态臂在决策表之前分流，不得落 ❌ 重派意见"
    );
    // 审计留痕：decision=transient_retry + attempt/cap/target/fail_class。
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(details.contains("transient_retry"), "{details}");
    assert!(details.contains("llm_rate_limit"), "{details}");
    assert!(details.contains("\"attempt\":1"), "{details}");
    assert!(details.contains("\"cap\":2"), "{details}");
    // 内存计数 = 1（单回合内累计；重启清零语义见批二计划）。
    assert_eq!(
        transient_retry_count_for_tests(&transient_key_for(&deps.home, issue.id)),
        Some(1),
        "首回合退避后计数应为 1"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 连发到超限（cap=2，第三次 FAIL）：落回决策表——round 已被瞬态回合
/// 推到 2（派发行 3 行）≥ max_redispatch=2 → EscalateHuman 转人工；
/// 计数超限清零。全程有界（瞬态回合 2 + 表内终态 1）。
#[tokio::test]
async fn transient_retry_cap_exhaustion_falls_back_to_table_and_escalates() {
    let (deps, _ws) = review_deps("p8-transient-cap");
    write_board_config(
        &deps.home,
        r#"{"review": {"transient_retry_max": 2, "transient_retry_delay_secs": 0}}"#,
    );
    // 总监穷尽适配（停车出口接总监批3）：判不可达成 → 决策表转人工终局语义对齐。
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", ""),
        }),
    );
    let issue = issue_in_review_cluster(
        &deps.store,
        "瞬态退避超限",
        "[CHECK] re:验收完成标志XYZ",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "task-tc-1", issue.id, "node-b");
    worker_transient_round(&deps.store, issue.id, "task-tc-1", "node-b", "llm_timeout");

    // 第 1、2 次 FAIL：瞬态退避（attempt 1/2、2/2）。
    for round in 1..=2 {
        let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
            .await
            .unwrap_or_else(|e| panic!("第 {round} 次退避必须闭环：{e}"));
        assert!(reviewed);
        let dispatches = deps.store.list_dispatches(issue.id).unwrap();
        assert_eq!(
            dispatches.len(),
            round + 1,
            "第 {round} 次退避后派发行 = {round}+1"
        );
        // worker 再失败 + 状态回 in_review（下一轮复评前提）。
        let task_id = dispatches[dispatches.len() - 1].task_id.clone();
        worker_transient_round(&deps.store, issue.id, &task_id, "node-b", "llm_timeout");
    }

    // 第 3 次 FAIL：attempt=3 > cap=2 → 清零落决策表 →
    // round=2 ≥ max_redispatch=2 → EscalateHuman（不再发车）。
    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("超限回合必须闭环不报错");
    assert!(reviewed);
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        3,
        "超限回合不得再退避发车"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        nemesis_board::IssueStatus::InReview,
        "转人工保持 in_review"
    );
    // 🤷 转人工评论 + 停车档案在场。
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("🤷 验收 agent 无法定案")),
        "必须有转人工评论"
    );
    assert!(
        deps.workspace
            .join("board/handoffs")
            .join(format!("{}.json", issue.number))
            .exists(),
        "EscalateHuman 走 park_with_handoff 单一收口，档案必须落盘"
    );
    // 审计序列：transient_retry ×2 → escalate_human。总监穷尽适配（批 3）
    // ：超限臂 terminal_close 先记一行 escalate_human（director_exhausted）
    // 、Parked 补记原臂 escalate_human 行——尾段两行同词，序列 4 项。
    let decisions: Vec<String> = deps
        .store
        .list_activity(issue.id)
        .unwrap()
        .iter()
        .filter(|a| a.action == "auto_decide")
        .map(|a| {
            a.details
                .as_deref()
                .unwrap_or("")
                .split('"')
                .skip_while(|s| *s != "decision")
                .nth(2)
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert_eq!(
        decisions,
        vec![
            "transient_retry",
            "transient_retry",
            "escalate_human",
            "escalate_human"
        ],
        "决策审计序列必须完整：两轮退避 + 终局行 + 超限转人工原臂补记"
    );
    // 超限清零（落回决策表 = 回合作废）。
    assert_eq!(
        transient_retry_count_for_tests(&transient_key_for(&deps.home, issue.id)),
        None,
        "超限回合必须清零计数"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 非瞬态 FAIL（无 fail_class 标记 = 决策表预算逻辑）：不进退避臂，
/// 正常 ❌ 重派路径；上一回合遗留计数被清零（单次连续回合不变量）。
#[tokio::test]
async fn non_transient_fail_bypasses_backoff_and_clears_counter() {
    let (deps, _ws) = review_deps("p8-transient-clear");
    write_board_config(
        &deps.home,
        r#"{"review": {"transient_retry_max": 2, "transient_retry_delay_secs": 0}}"#,
    );
    let issue = issue_in_review(
        &deps.store,
        "非瞬态不退避",
        "[CHECK] re:验收完成标志XYZ",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "task-nt-1", issue.id, "node-b");
    // 预置上一回合遗留计数（模拟此前瞬态回合中断）。
    transient_retry_bump(&transient_key_for(&deps.home, issue.id));
    // ⛔ 失败评论无 fail_class 标记行（旧 worker / 分类缺失形态）。
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "⛔ 任务失败\n交付缺失：要求的文件不存在。".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("非瞬态路径必须闭环不报错");
    assert!(reviewed);

    // 正常 ❌ 重派（决策表 round=0 < max_redispatch=2）。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        2,
        "非瞬态 FAIL 走正常重派"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("❌ agent 验收未通过")),
        "必须有 ❌ 重派意见"
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("⏳")),
        "非瞬态不得落退避评论"
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    assert!(
        decide
            .details
            .as_deref()
            .unwrap_or("")
            .contains("\"decision\":\"redispatch\""),
        "{}",
        decide.details.as_deref().unwrap_or("")
    );
    // 遗留计数被清零。
    assert_eq!(
        transient_retry_count_for_tests(&transient_key_for(&deps.home, issue.id)),
        None,
        "非瞬态回合必须清零上一回合遗留计数"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------- 停车推送（park_with_handoff → notify hook 集成） ----------
//
// 发射面门控单测在 notify/tests.rs（enabled/disabled/目标空/hook 缺席）；
// 本测试证明停车闸单点 → emit → hook 的真实接线（token_budget 闸 →
// 停车档案 → 推送回调载荷正确，stop_kind 语义位 = budget）。

#[tokio::test]
async fn park_handoff_fires_notify_hook_when_configured() {
    use super::{HOOK_TEST_LOCK, ParkNotice, set_park_notify_hook};
    use std::sync::{Arc, Mutex};

    // notify hook 槽是全局（装/拆互扰）——持锁串行；瞬态计数表键含
    // home，本测试与其余测试天然隔离，无需计数锁。
    let _hook_guard = HOOK_TEST_LOCK.lock().await;
    let (deps, _ws) = review_deps("p8-notify-park");
    // 停车推送开启（telegram/42）+ token_budget 闸（确定性停车）。
    write_board_config(
        &deps.home,
        r#"{"notify": {"enabled": true, "channel": "telegram", "chat_id": "42"}}"#,
    );
    let collected: Arc<Mutex<Vec<(String, String, String, String)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let sink = collected.clone();
    set_park_notify_hook(Some(Arc::new(
        move |n: &ParkNotice, channel: &str, chat_id: &str| {
            sink.lock().unwrap().push((
                n.issue_number.clone(),
                n.stop_kind.to_string(),
                channel.to_string(),
                chat_id.to_string(),
            ));
        },
    )));

    let issue = issue_in_review(
        &deps.store,
        "停车推送",
        "[CHECK] re:验收完成标志XYZ",
        "## 结论\n预算耗尽",
    );
    seed_dispatch(&deps.store, "task-np-1", issue.id, "node-b");
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("node-b"),
            content: "⛔ 任务失败\n💰 会话 token 预算耗尽（1500/1000）。\nfail_class: token_budget"
                .to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Comment,
        })
        .unwrap();

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("token 预算停车路径必须闭环");
    assert!(reviewed);

    let got = collected.lock().unwrap();
    assert_eq!(got.len(), 1, "停车必须触发一次推送");
    assert_eq!(got[0].0, issue.number, "载荷 issue_number");
    assert_eq!(got[0].1, "budget", "载荷 stop_kind（token 预算闸分型）");
    assert_eq!(got[0].2, "telegram", "channel 由发射面从 config 传入");
    assert_eq!(got[0].3, "42", "chat_id 由发射面从 config 传入");
    set_park_notify_hook(None);
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------- 双档混源 F2：本地接收者词不进集群取证自检 ----------

/// G2 根修回归锁：本地档单（账本 worker_id = 接收者词 `self` /
/// `expert:<slug>`）评审挂取证需求时，旧行为落进集群取证臂——
/// dispatch_selfcheck 对着接收者词发 submit_peer_chat 必败 → ⛔ 取证
/// 派发失败 → 转人工兜底虽不悬挂，但「⛔ 取证派发失败」是假故障（工件
/// 就在本机项目目录，取证该走执行型评审轮/人工，不该自发自收）。
/// F2 后本地词直接跳过自检分支：无自检派发、无假故障评论，按现有结论
/// （UNSURE）正常转人工。
#[tokio::test]
async fn selfcheck_local_receiver_word_skips_dispatch_selfcheck() {
    use nemesis_board::IssueStatus;
    for worker in ["self", "expert:cpp"] {
        // deps 名带 worker（冒号换横杠：home 目录按进程+名字派生，Windows
        // 路径吃不了 `:`；换名也避免两轮共用同一个 board.db——SQLite 句柄
        // 未释放时 remove_dir_all 静默失败）。
        let tag = worker.replace(':', "-");
        let (deps, _ws) = review_deps(&format!("b2f2-local-selfcheck-{tag}"));
        write_board_config(&deps.home, r#"{"review":{"selfcheck":true}}"#);
        let issue = issue_in_review(&deps.store, "本地单取证不自发自收", "", "## 结论\n交付完成");
        seed_dispatch(&deps.store, "t-b2f2-local", issue.id, worker);
        attach_loop(
            &deps,
            Arc::new(CapturingLlm {
                director_reply: Some(director_infeasible_reply()),
                negotiation_reply: None,
                prompts: std::sync::Mutex::new(Vec::new()),
                reply: r#"{"verdict":"UNSURE","reasons":["证据不足"],"gap":"缺运行输出","need_evidence":true,"evidence_request":"请贴运行输出"}"#.to_string(),
            }),
        );

        let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
            .await
            .unwrap_or_else(|e| panic!("[{worker}] 本地词取证跳过必须闭环: {e}"));
        assert!(reviewed);
        let comments = deps.store.list_comments(issue.id).unwrap();
        assert!(
            !comments.iter().any(|c| c.content.contains("取证派发失败")),
            "[{worker}] 本地词不得落集群取证臂的假故障评论: {:?}",
            comments.iter().map(|c| &c.content).collect::<Vec<_>>()
        );
        assert!(
            !comments.iter().any(|c| c.content.contains("验收暂缓")),
            "[{worker}] 本地词不得挂起等取证（⏳ 验收暂缓是集群取证臂评论）"
        );
        assert!(
            !comments
                .iter()
                .any(|c| c.content.contains("执行档案直读取证")),
            "[{worker}] 本地词不得走集群档案直读臂（本地无档案合并记录）"
        );
        // 批 3 两层评论契约：事实评论 + 🎩 终局评论（ask 字样由终局承载）。
        assert!(
            comments
                .iter()
                .any(|c| c.content.contains("验收 agent 无法定案")),
            "[{worker}] UNSURE 按现有结论落转人工事实评论: {:?}",
            comments.iter().map(|c| &c.content).collect::<Vec<_>>()
        );
        assert!(
            comments.iter().any(|c| c.content.contains("请人工裁决")),
            "[{worker}] 终局评论必须落裁决 ask（🎩 穷尽评论）"
        );
        assert_eq!(
            deps.store.get_issue(issue.id).unwrap().status,
            IssueStatus::InReview,
            "[{worker}] 取证需求交给执行型评审/人工，不悬挂不假故障"
        );
        assert!(
            !deps.selfcheck.has_inflight(issue.id),
            "[{worker}] 本地词不注册在途自检"
        );
        let _ = std::fs::remove_dir_all(&deps.home);
    }
}

// ---------- 双档混源 F5：必检计划闸对本地档诚实跳过 ----------

/// 根修回归锁：require_check_plan=true + 本地档交付（capture 恒传空
/// checks——「本地无 checks 捕获接线，诚实缺席」）——旧行为对账恒「未
/// 执行」→ 本地单 PASS 恒降级 FAIL → 本地重派循环到熔断，本地档全自动
/// 流转断裂。F5 后必检闸对本地接收者词诚实跳过 + 评论留痕，PASS 成立
/// 照常收货。集群词的 enforcement 臂由既有
/// check_plan_unran_item_downgrades_pass_to_fail 钉死（跳过臂若向集群词
/// 泄漏该测试必红），此处不再重复对照。
#[tokio::test]
async fn check_plan_local_delivery_honestly_skipped() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps_taskdb("checkplan-local-skip");
    write_board_config(
        &deps.home,
        r#"{"auto_accept":true,"review":{"require_check_plan":true}}"#,
    );
    let issue = issue_in_review(
        &deps.store,
        "本地单必检闸跳过",
        "完成后运行 `cargo test -p demo` 验证。",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "t-checkplan-local", issue.id, "expert:cpp");
    // 生产本地交付形态：capture 恒传空 checks。
    deps.cluster
        .task_db()
        .unwrap()
        .record_delivery(
            "cluster_result",
            None,
            "t-checkplan-local",
            &serde_json::json!({
                "node": "expert:cpp",
                "delivery": {
                    "commit": "localcommit1",
                    "tree": "localtree001",
                    "patch_truncated": false,
                    "patch_path": "logs/deliveries/t-checkplan-local.patch",
                    "checks": []
                }
            }),
            false,
        )
        .unwrap();
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("本地单必检跳过闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Done,
        "本地档 checks 缺席不得把 PASS 拖成 FAIL（重派循环熔断）"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("必检计划闸跳过") && c.content.contains("本地档")),
        "跳过必须留痕（人工按反引号命令自行核验）: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("🔍 必检计划闸")),
        "不得落降级 FAIL 的闸评论: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------- 双档混源 F4：本地交付工作集落定 ----------

/// 带 project（directory 可选）的 in_review 待验单（F4 夹具件；proj 名
/// 必传——同 store 多项目时 project.name 有 UNIQUE 约束）。
fn f4_project_issue(
    deps: &BoardReviewDeps,
    proj_name: &str,
    dir: Option<&std::path::Path>,
) -> nemesis_board::Issue {
    let pid = deps
        .store
        .create_project(
            proj_name,
            "",
            None,
            "",
            "",
            dir.map(|p| p.to_str().unwrap()),
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    let creator = nemesis_board::Actor::agent("node-a");
    let issue = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "本地交付落定单".to_string(),
            priority: 2,
            creator: creator.clone(),
            project_id: Some(pid),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(
            issue.id,
            nemesis_board::models::IssueStatus::InProgress,
            &creator,
        )
        .unwrap();
    deps.store
        .transition_issue(
            issue.id,
            nemesis_board::models::IssueStatus::InReview,
            &creator,
        )
        .unwrap();
    deps.store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::agent("expert"),
            content: "## 结论\n交付完成".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::Delivery,
        })
        .unwrap();
    issue
}

/// 根修回归锁：本地交付 = 项目目录工作树就地 diff（无 commit），收货
/// 后脏树残留 → 同项目下一个集群单的基线导出（HEAD 树）不含本次改动 →
/// 陈旧基线 + 同文件编辑合并冲突。settle 在收货（AutoAccept）时把工作集
/// 落一笔 commit，基线接续成立。集群单此处工作树已被合并同步，天然
/// no-op（干净树臂另一测钉死）。
#[test]
fn settle_local_delivery_commits_dirty_worktree() {
    let (deps, _ws) = review_deps("f4-settle-dirty");
    let root = deps.home.join("proj-repo");
    std::fs::create_dir_all(&root).unwrap();
    nemesis_board::git_repo::ensure_repo(&root).unwrap();
    std::fs::write(root.join("a.txt"), "base").unwrap();
    let base = nemesis_board::git_repo::commit_worktree(&root, "init")
        .unwrap()
        .unwrap();
    // 模拟本地 worker 就地改动（本地交付不改历史）。
    std::fs::write(root.join("a.txt"), "local edit").unwrap();
    let issue = f4_project_issue(&deps, "落地项目", Some(&root));

    settle_local_delivery_worktree(&deps, &issue, Some("t-f4-1"));

    let head = nemesis_board::git_repo::head_commit_hex(&root)
        .unwrap()
        .unwrap();
    assert_ne!(head, base, "脏工作树必须落一笔落定 commit");
    assert!(
        nemesis_board::git_repo::workdir_is_clean(&root).unwrap(),
        "落定后工作树必须干净（后续集群单基线导出接续）"
    );
    assert!(
        !deps
            .store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("本地交付工作集落定失败")),
        "成功路径不得落失败留痕"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[test]
fn settle_local_delivery_clean_tree_is_noop() {
    let (deps, _ws) = review_deps("f4-settle-clean");
    let root = deps.home.join("proj-repo");
    std::fs::create_dir_all(&root).unwrap();
    nemesis_board::git_repo::ensure_repo(&root).unwrap();
    std::fs::write(root.join("a.txt"), "base").unwrap();
    let base = nemesis_board::git_repo::commit_worktree(&root, "init")
        .unwrap()
        .unwrap();
    let issue = f4_project_issue(&deps, "落地项目", Some(&root));

    settle_local_delivery_worktree(&deps, &issue, Some("t-f4-2"));

    let head = nemesis_board::git_repo::head_commit_hex(&root)
        .unwrap()
        .unwrap();
    assert_eq!(
        head, base,
        "干净工作树（集群单合并后形态）= no-op 不落空 commit"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[test]
fn settle_local_delivery_no_directory_or_non_git_is_noop() {
    let (deps, ws) = review_deps("f4-settle-nodir");
    // 存量项目无目录：不参与档案管线，无需落定（no-op 不炸）。
    let issue_no_dir = f4_project_issue(&deps, "无目录项目", None);
    settle_local_delivery_worktree(&deps, &issue_no_dir, Some("t-f4-3a"));
    // 目录在场但非 git 仓库：同样 no-op。
    let plain = ws.join("plain-dir");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("x.txt"), "1").unwrap();
    let issue_plain = f4_project_issue(&deps, "非git项目", Some(&plain));
    settle_local_delivery_worktree(&deps, &issue_plain, Some("t-f4-3b"));
    for id in [issue_no_dir.id, issue_plain.id] {
        assert!(
            !deps
                .store
                .list_comments(id)
                .unwrap()
                .iter()
                .any(|c| c.content.contains("本地交付工作集落定失败")),
            "no-op 路径不得落失败留痕"
        );
    }
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 接线臂（AutoAccept 收货路径）：PASS + auto_accept 收货后项目工作树
/// 必须已落定——验收闭环即基线接续，不等下一个集群单合并前的兜底网。
#[tokio::test]
async fn local_delivery_auto_accept_commits_project_worktree() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("f4-autoaccept-settle");
    write_board_config(&deps.home, r#"{"auto_accept":true}"#);
    let root = deps.home.join("proj-repo");
    std::fs::create_dir_all(&root).unwrap();
    nemesis_board::git_repo::ensure_repo(&root).unwrap();
    std::fs::write(root.join("deliverable.txt"), "v1").unwrap();
    let base = nemesis_board::git_repo::commit_worktree(&root, "init")
        .unwrap()
        .unwrap();
    std::fs::write(root.join("deliverable.txt"), "v2 local work").unwrap();
    let issue = f4_project_issue(&deps, "收货落定项目", Some(&root));
    seed_dispatch(&deps.store, "t-f4-auto", issue.id, "expert:cpp");
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("本地单收货落定闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Done,
        "PASS + auto_accept 照常收货"
    );
    let head = nemesis_board::git_repo::head_commit_hex(&root)
        .unwrap()
        .unwrap();
    assert_ne!(head, base, "收货路径必须把本地工作集落定成 commit");
    assert!(
        nemesis_board::git_repo::workdir_is_clean(&root).unwrap(),
        "收货后项目工作树必须干净"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------- 交付形态注记（拍板，2026-12-01） ----------

#[test]
fn form_note_local_states_weak_check_policy() {
    let note = render_execution_form_note(nemesis_board::ExecutionTier::Local)
        .expect("本地档必有形态注记");
    assert!(note.contains("交付形态说明"), "注记必须带节标题");
    assert!(
        note.contains("没有系统变更集"),
        "必须点名 changeset 缺席事实"
    );
    assert!(note.contains("也不是 git 仓库"), "必须点名非 git 形态事实");
    assert!(
        note.contains("worker 交付声明 + 目标产物"),
        "必须给出弱核对口径"
    );
    assert!(
        note.contains("不得据此记 gap 或投 UNSURE"),
        "必须钉住证据级纪律"
    );
}

#[test]
fn form_note_cluster_is_none() {
    // 集群档不注入注记：merged-changeset（F- 段）在场照常硬核对。
    assert!(render_execution_form_note(nemesis_board::ExecutionTier::Cluster).is_none());
}

#[test]
fn effective_execution_issue_explicit_beats_project() {
    use nemesis_board::ExecutionTier;
    assert_eq!(
        effective_execution(Some(ExecutionTier::Cluster), Some(ExecutionTier::Local)),
        ExecutionTier::Cluster,
        "子单显式档最大"
    );
    assert_eq!(
        effective_execution(Some(ExecutionTier::Local), Some(ExecutionTier::Cluster)),
        ExecutionTier::Local,
        "子单显式档最大（反向同断）"
    );
}

#[test]
fn effective_execution_falls_back_to_project_then_default() {
    use nemesis_board::ExecutionTier;
    assert_eq!(
        effective_execution(None, Some(ExecutionTier::Cluster)),
        ExecutionTier::Cluster,
        "子单缺席回落项目档"
    );
    assert_eq!(
        effective_execution(None, None),
        ExecutionTier::DEFAULT,
        "双缺席回落默认（Local）"
    );
}

// ---------------------------------------------------------------------------
// 接力确认机制纯函数层（relay.rs）：分支决策 / 处置解析 / 自继续计数 /
// 上游回查 / reject 消耗判定 / 交接包组装。
// ---------------------------------------------------------------------------

/// 构造一条可定制评论（relay 判定消费 author.kind/id + content + ctype）。
fn relay_comment(
    id: i64,
    kind: &str,
    author: &str,
    content: &str,
    ctype: nemesis_board::CommentType,
) -> nemesis_board::Comment {
    nemesis_board::Comment {
        id,
        issue_id: 1,
        author: nemesis_board::Actor {
            kind: kind.to_string(),
            id: author.to_string(),
        },
        content: content.to_string(),
        parent_id: None,
        ctype,
        created_at: 0,
    }
}

/// 表行种子夹具（批 4：relay 生命周期事实落 `relay_round` 表，判读函数
/// 消费表行 + 评论流；手工构造行，id 递增 = 时序，锚点评论 id 指向开轮
/// 镜像评论的假想 id）。
fn relay_round_row(
    id: i64,
    form: nemesis_board::RelayForm,
    state: nemesis_board::RelayRoundState,
    upstream: &str,
    target: &str,
    anchor_comment_id: i64,
    self_round: u32,
) -> nemesis_board::RelayRound {
    nemesis_board::RelayRound {
        id,
        issue_id: 1,
        form,
        upstream: upstream.to_string(),
        target: target.to_string(),
        self_round,
        state,
        anchor_comment_id,
        created_at: 0,
        closed_at: None,
    }
}

#[test]
fn relay_branch_successor_wins_even_with_self_history() {
    assert_eq!(
        relay_branch(Some("node-c".into()), 1, 2),
        RelayBranch::Successor("node-c".into()),
        "有可换后继时自继续历史不参与决策（D5A 首选换人）"
    );
}

#[test]
fn relay_branch_self_relay_ladder_counts_up_then_exhausts() {
    assert_eq!(
        relay_branch(None, 0, 2),
        RelayBranch::SelfRelay { round: 1 },
        "无后继第 1 轮自继续"
    );
    assert_eq!(
        relay_branch(None, 1, 2),
        RelayBranch::SelfRelay { round: 2 },
        "无后继第 2 轮自继续"
    );
    assert_eq!(
        relay_branch(None, 2, 2),
        RelayBranch::Exhausted,
        "自继续打满（count==max）→ 转人工（D10）"
    );
    assert_eq!(
        relay_branch(None, 5, 2),
        RelayBranch::Exhausted,
        "超限（计数漂移防御）同样停车"
    );
}

#[test]
fn relay_branch_max_zero_disables_self_relay() {
    assert_eq!(
        relay_branch(None, 0, 0),
        RelayBranch::Exhausted,
        "self_relay_max=0 = 自继续也关（0 是关不是无限的仓库惯例）"
    );
}

// ---------- 接力后继池换人池修正（BUG-20261227-056） ----------

/// 接力池候选夹具：id 兼作 name（rank 同分平序确定性锚——字典序/输入序
/// 两种平序规则下 arch-1 都排 dev-1 之前，保证无过滤时 RED 方向成立）。
fn relay_pool_candidate(id: &str, professions: &[&str]) -> nemesis_board::PeerCandidate {
    nemesis_board::PeerCandidate {
        id: id.to_string(),
        name: id.to_string(),
        role: "worker".to_string(),
        tags: Vec::new(),
        capabilities: Vec::new(),
        professions: professions.iter().map(|s| s.to_string()).collect(),
        tier: Some("big".to_string()),
        runtime_backend: None,
    }
}

#[test]
fn relay_pool_excludes_designer_professions() {
    let (deps, _ws) = review_deps("relay-pool-designer");
    let issue = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "接力池修正回归单".to_string(),
            ..Default::default()
        })
        .unwrap();
    // 架构师候选不进接力池（批 1 换人池修正补挂 relay 面）——池修正后
    // dev-1 是唯一候选；无过滤时 arch-1（平序在前）会被选中（变异 RED 面）。
    let picked = pick_relay_target_from(
        &deps,
        &issue,
        &[],
        vec![
            relay_pool_candidate("arch-1", &["architecture"]),
            relay_pool_candidate("dev-1", &["dev:rust"]),
        ],
    );
    assert_eq!(
        picked.as_deref(),
        Some("dev-1"),
        "架构师/产品职能不进接力后继池（relay 本就是一次重派）"
    );
}

#[test]
fn relay_pool_keeps_designers_when_issue_requires_them() {
    let (deps, _ws) = review_deps("relay-pool-designer-carveout");
    let issue = deps
        .store
        .create_issue(nemesis_board::NewIssue {
            title: "架构修订单".to_string(),
            required_profession: Some("architecture".to_string()),
            ..Default::default()
        })
        .unwrap();
    // 本单自身要求 architecture → 过滤放行（carve-out，否则无候选）；
    // arch-1 命中需求 rank 排前被选。
    let picked = pick_relay_target_from(
        &deps,
        &issue,
        &[],
        vec![
            relay_pool_candidate("arch-1", &["architecture"]),
            relay_pool_candidate("dev-1", &["dev:rust"]),
        ],
    );
    assert_eq!(
        picked.as_deref(),
        Some("arch-1"),
        "本单要求该职能时不过滤（修订单定向派发不受影响）"
    );
}

/// 接力包上游交付污染回归锁（BUG-20261203-016）：混源形态（集群档派给
/// 本节点，dispatch worker_id==node-a==评审者署名 id，重平衡事故面的
/// 合法常见形态）下，晚于交付落库的评审者意见评论（reviewer 署名 =
/// Actor::agent(node-a)；停车/retrigger 复评轮的标准产物）不得顶掉被
/// 评审的 worker 交付——旧重扫只认 author==last_worker 一道闸，作者
/// 退化时把评审意见装进接力包「上游交付」，后继/自继续 worker 拿停车
/// 文案当交付基础（与包内 review_reasons/gap 指向的被评文本自相矛盾）。
/// 修复 = 复用主提取产物 worker_report（verdict 即基于它做出，单一真相源）。
#[tokio::test]
async fn relay_package_delivery_reuses_reviewed_report_not_reviewer_opinion() {
    use nemesis_board::models::{ExecutionTier, dispatch_state};
    use nemesis_board::{Actor, CommentType, IssueStatus, NewComment, NewIssue};

    // 捕获执行面：declares("node-a") 走归属路由（确定性命中，避开注册序
    // 探针竞态）；submit 捕获 DispatchRequest.prompt（接力包随
    // review_feedback 渲染进 prompt）。unique id 不与 "local" stub 冲突，
    // declares 仅 node-a 不影响他测的 self/node-b/c/d 路由。
    struct RelayCaptureBackend(std::sync::Mutex<Vec<String>>);
    impl nemesis_web::handlers::board::ExecutionBackend for RelayCaptureBackend {
        fn id(&self) -> &str {
            "relay-capture"
        }

        fn declares(&self) -> Vec<nemesis_web::handlers::board::BackendCandidate> {
            vec![nemesis_web::handlers::board::BackendCandidate {
                id: "node-a".into(),
                name: "node-a".into(),
                role: "worker".into(),
                tags: vec![],
                capabilities: vec![],
                professions: vec![],
                tier: Some("big".into()),
                runtime_backend: None,
            }]
        }

        fn can_run(
            &self,
            req: &nemesis_web::handlers::board::DispatchRequest,
        ) -> Result<bool, String> {
            Ok(req.target == "node-a")
        }

        fn max_inflight(&self, _node_id: &str) -> Option<u32> {
            None
        }

        fn supports_file_anchor(&self, _node_id: &str) -> bool {
            true
        }

        fn begin(
            &self,
            _req: &nemesis_web::handlers::board::DispatchRequest,
        ) -> Result<String, String> {
            Ok(format!("relay-cap-{}", uuid::Uuid::new_v4()))
        }

        fn submit(
            &self,
            _task_id: &str,
            req: nemesis_web::handlers::board::DispatchRequest,
        ) -> Result<nemesis_web::handlers::board::BackendAdmission, String> {
            self.0
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(req.prompt);
            Ok(nemesis_web::handlers::board::BackendAdmission {
                canonical_worker: "node-a".into(),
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
    let captured = std::sync::Arc::new(RelayCaptureBackend(Default::default()));
    nemesis_web::handlers::board::register_execution_backend(
        captured.clone() as std::sync::Arc<dyn nemesis_web::handlers::board::ExecutionBackend>
    );

    // seed_worker_nodes=false = 集群注册表空 → 无后继 → 自继续臂
    //（target = 尾派发 worker = "node-a"），接力派发落捕获执行面。
    let (deps, _ws) = review_deps_ex("relay-report-poison", false);
    // relay 分支仅在 unlimited 可达（决策表 UNSURE→Redispatch 的唯一入口）。
    write_board_config(
        &deps.home,
        r#"{"unlimited_mode":true,"relay":{"enabled":true,"self_relay_max":2}}"#,
    );

    // 混源形态夹具：交付与评审者意见同署名 agent("node-a")，意见晚于
    // 交付落库 = retrigger 复评轮的标准时序（停车意见残留 + 无新交付
    // 直跑评审）。验收标准无 [CHECK] 锚点 → 签名 = unsure|no-anchors。
    let reviewer = Actor::agent("node-a");
    let created = deps
        .store
        .create_issue(NewIssue {
            title: "接力包交付污染".into(),
            description: String::new(),
            priority: 2,
            acceptance_criteria: Some("交付内完成即可（无锚点）".into()),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .set_issue_execution(created.id, Some(ExecutionTier::Cluster), &reviewer)
        .unwrap();
    deps.store
        .transition_issue(created.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(created.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: created.id,
            author: Actor::agent("node-a"),
            content: "真实交付正文：RELAY_DELIVERY_TEXT_QWX".into(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: created.id,
            author: Actor::agent("node-a"),
            content: "评审者停车意见：RELAY_OPINION_TEXT_QWX".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
    let issue = deps.store.get_issue(created.id).unwrap();
    deps.store
        .insert_dispatch("task-rp-1", issue.id, "node-a", &Actor::agent("node-a"))
        .unwrap();
    deps.store
        .finish_dispatch("task-rp-1", dispatch_state::DONE)
        .unwrap();
    // 预置 UNSURE 计数 1（文件账本自动落盘）：本轮 UNSURE 即达阈（默认 2），
    // 单轮评审直达接力分支。
    nemesis_board::fail_streak::FailStreakLedger::load(&deps.workspace)
        .record_and_check(issue.id, "unsure|no-anchors");

    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("UNSURE", "证据不足"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("UNSURE 达闸接力闭环");
    assert!(reviewed);

    // 接力包断言：prompt 携带被评审的 worker 交付文本，不带评审者意见。
    let prompts = captured.0.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(prompts.len(), 1, "接力派发必须恰好发车一次: {prompts:?}");
    assert!(
        prompts[0].contains("RELAY_DELIVERY_TEXT_QWX"),
        "接力包必须携带被评审的 worker 交付文本: {}",
        prompts[0]
    );
    assert!(
        !prompts[0].contains("RELAY_OPINION_TEXT_QWX"),
        "接力包不得携带评审者意见文本（旧重扫 author 一道闸在混源形态被意见顶掉）: {}",
        prompts[0]
    );
}

#[test]
fn parse_relay_disposal_three_values_line_prefix() {
    let body = "我核对完了。\nRELAY_DISPOSAL: confirm\n理由：交付与目标一致。";
    assert_eq!(parse_relay_disposal(body), Some(RelayDisposal::Confirm));
    assert_eq!(
        parse_relay_disposal("RELAY_DISPOSAL: fix_then_confirm"),
        Some(RelayDisposal::FixThenConfirm)
    );
    assert_eq!(
        parse_relay_disposal("  RELAY_DISPOSAL:  reject  "),
        Some(RelayDisposal::Reject),
        "行首空白与值尾空白容忍"
    );
    assert_eq!(
        parse_relay_disposal("RELAY_DISPOSAL: whatever"),
        None,
        "未知值不猜（KNOWN 白名单纪律）"
    );
    assert_eq!(parse_relay_disposal("没有任何标记"), None);
    // 行中提及不算（行首 trim 后前缀匹配）：
    assert_eq!(
        parse_relay_disposal("记得写 RELAY_DISPOSAL: confirm 标记"),
        None
    );
}

#[test]
fn extract_reject_gap_list_after_marker_line() {
    let body = "结论如下\nRELAY_DISPOSAL: reject\n差距：\n1. 架构错了\n2. 缺测试";
    assert_eq!(
        extract_reject_gap_list(body),
        Some("差距：\n1. 架构错了\n2. 缺测试".to_string())
    );
    assert_eq!(
        extract_reject_gap_list("RELAY_DISPOSAL: reject"),
        None,
        "reject 后无清单 → None（调用方诚实降级）"
    );
    assert_eq!(
        extract_reject_gap_list("RELAY_DISPOSAL: reject\n   "),
        None,
        "纯空白清单同样 None"
    );
    assert_eq!(extract_reject_gap_list("无标记"), None);
    // 截断上限（RELAY_REJECT_GAP_CAP）：
    let long = format!(
        "RELAY_DISPOSAL: reject\n{}",
        "x".repeat(RELAY_REJECT_GAP_CAP + 100)
    );
    let got = extract_reject_gap_list(&long).unwrap();
    assert!(got.chars().count() <= RELAY_REJECT_GAP_CAP + 10);
    assert!(!got.contains("（原文过长，已截断）"));
    assert_eq!(got.chars().count(), RELAY_REJECT_GAP_CAP);
}

#[test]
fn count_consecutive_self_relay_counts_and_breaks() {
    use nemesis_board::{RelayForm, RelayRoundState};
    let self_round = |id: i64, anchor: i64, n: u32| {
        relay_round_row(
            id,
            RelayForm::SelfRelay,
            RelayRoundState::Open,
            "node-a",
            "node-a",
            anchor,
            n,
        )
    };
    // 纯自继续 2 轮：
    let rounds = vec![self_round(1, 10, 1), self_round(2, 20, 2)];
    assert_eq!(count_consecutive_self_relay(&rounds, &[]), 2);
    // 换人接力轮打断（换人后自继续重新起算）：
    let rounds = vec![
        self_round(1, 10, 1),
        relay_round_row(
            2,
            RelayForm::Handoff,
            RelayRoundState::Open,
            "node-a",
            "node-b",
            20,
            0,
        ),
        self_round(3, 30, 1),
    ];
    assert_eq!(
        count_consecutive_self_relay(&rounds, &[]),
        1,
        "换人后计数重新起算"
    );
    // admin 评论打断（人工介入=新信息：介入前的计数作废，介入后的
    // 新自继续轮重新起算仍计数——它同样是未经核验的一轮）：
    let rounds = vec![self_round(1, 1, 1), self_round(2, 3, 2)];
    let cs = vec![relay_comment(
        2,
        "admin",
        "boss",
        "我看了一下，继续",
        nemesis_board::CommentType::Comment,
    )];
    assert_eq!(
        count_consecutive_self_relay(&rounds, &cs),
        1,
        "admin 打断后自介入后的轮次重新起算"
    );
    // 已确认轮打断（接力闭环 = 计数作废）：
    let rounds = vec![
        self_round(1, 10, 1),
        relay_round_row(
            2,
            RelayForm::SelfRelay,
            RelayRoundState::Confirmed,
            "node-a",
            "node-a",
            20,
            2,
        ),
        self_round(3, 30, 3),
    ];
    assert_eq!(
        count_consecutive_self_relay(&rounds, &[]),
        1,
        "闭合后重新起算"
    );
    // agent/system 流程噪声不打断：
    let rounds = vec![self_round(1, 10, 1), self_round(2, 30, 2)];
    let cs = vec![relay_comment(
        2,
        "agent",
        "node-a",
        "✅ worker 汇报完成：改完了",
        nemesis_board::CommentType::Delivery,
    )];
    assert_eq!(
        count_consecutive_self_relay(&rounds, &cs),
        2,
        "worker 交付是两轮接力间的正常噪声"
    );
    // 无轮次：
    assert_eq!(count_consecutive_self_relay(&[], &[]), 0);
}

#[test]
fn relay_reject_retarget_happy_path_handoff_reject() {
    use nemesis_board::{RelayForm, RelayRoundState};
    let rounds = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Open,
        "node-a",
        "node-b",
        5,
        0,
    )];
    let cs = vec![
        // 锚点之前的上游交付（id ≤ anchor）必须被锚点过滤掉：
        relay_comment(
            2,
            "agent",
            "node-a",
            "✅ worker 汇报完成：做完了\nRELAY_DISPOSAL: reject\n冒充清单",
            nemesis_board::CommentType::Delivery,
        ),
        relay_comment(
            6,
            "agent",
            "node-b",
            "核对了上游，方向错了。\nRELAY_DISPOSAL: reject\n移交差距清单：\n1. 用了错的数据源\n2. 没写持久层",
            nemesis_board::CommentType::Delivery,
        ),
    ];
    assert_eq!(
        relay_reject_retarget(&rounds, &cs),
        Some(RelayReject {
            round_id: 1,
            upstream: "node-a".to_string(),
            gap_list: "移交差距清单：\n1. 用了错的数据源\n2. 没写持久层".to_string(),
            relay_worker: "node-b".to_string(),
        }),
        "handoff 开轮 + 锚点后接力 worker reject → 表行轮 + 退回三要素（锚点前 reject 不计）"
    );
}

#[test]
fn relay_reject_retarget_negative_forms() {
    use nemesis_board::{RelayForm, RelayRoundState};
    let reject_body = "RELAY_DISPOSAL: reject\n差距 1";
    let agent_at = |id: i64, author: &str, body: &str| {
        relay_comment(
            id,
            "agent",
            author,
            body,
            nemesis_board::CommentType::Delivery,
        )
    };
    // 自继续轮 reject 自己不成立：
    let rounds = vec![relay_round_row(
        1,
        RelayForm::SelfRelay,
        RelayRoundState::Open,
        "node-a",
        "node-a",
        1,
        1,
    )];
    let cs = vec![agent_at(2, "node-a", reject_body)];
    assert_eq!(
        relay_reject_retarget(&rounds, &cs),
        None,
        "自继续形态不进 reject 臂"
    );
    // confirm / 无标记 → 正常评审：
    let rounds = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Open,
        "node-a",
        "node-b",
        1,
        0,
    )];
    let cs = vec![agent_at(2, "node-b", "RELAY_DISPOSAL: confirm\n续完了")];
    assert_eq!(relay_reject_retarget(&rounds, &cs), None);
    let rounds = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Open,
        "node-a",
        "node-b",
        1,
        0,
    )];
    let cs = vec![agent_at(2, "node-b", "交付完成（未按契约写标记）")];
    assert_eq!(
        relay_reject_retarget(&rounds, &cs),
        None,
        "无处置标记正常评审兜底"
    );
    // 已消费（state=rejected）→ 不重扫（防乒乓）：
    let rounds = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Rejected,
        "node-a",
        "node-b",
        1,
        0,
    )];
    let cs = vec![
        agent_at(2, "node-b", reject_body),
        agent_at(3, "node-a", "✅ worker 汇报完成：已按清单修正"),
    ];
    assert_eq!(
        relay_reject_retarget(&rounds, &cs),
        None,
        "轮已闭合 rejected：同一 reject 不再重扫（A↔B 乒乓防线）"
    );
    // 已闭合（confirmed）后旧 reject 残留同样不重扫：
    let rounds = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Confirmed,
        "node-a",
        "node-b",
        1,
        0,
    )];
    let cs = vec![agent_at(2, "node-b", reject_body)];
    assert_eq!(relay_reject_retarget(&rounds, &cs), None);
    // 无任何轮次：
    let cs = vec![agent_at(1, "node-a", reject_body)];
    assert_eq!(relay_reject_retarget(&[], &cs), None);
    // 上游缺失（开轮记录损坏）→ 退回无目标，诚实 None：
    let rounds = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Open,
        "",
        "node-b",
        1,
        0,
    )];
    let cs = vec![agent_at(2, "node-b", reject_body)];
    assert_eq!(
        relay_reject_retarget(&rounds, &cs),
        None,
        "上游缺失退回无目标"
    );
}

#[test]
fn relay_reject_retarget_ignores_system_noise_after_anchor() {
    use nemesis_board::{RelayForm, RelayRoundState};
    // 锚点后只有 system 评论 + 非 reject agent 评论 → None（first-match
    // 只认 agent 作者的 reject 处置）。
    let rounds = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Open,
        "node-a",
        "node-b",
        1,
        0,
    )];
    let cs = vec![
        relay_comment(
            2,
            "system",
            "board-review",
            "⏳ 派发中",
            nemesis_board::CommentType::System,
        ),
        relay_comment(
            3,
            "agent",
            "node-b",
            "看了一圈，上游没问题",
            nemesis_board::CommentType::Comment,
        ),
    ];
    assert_eq!(relay_reject_retarget(&rounds, &cs), None);
}

#[test]
fn relay_closure_due_unclosed_handoff_round_closes() {
    use nemesis_board::{RelayForm, RelayRoundState};
    // 未闭合接力轮（最新轮 = handoff open）后继交付收货 → 应落闭合。
    let rounds = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Open,
        "node-a",
        "node-b",
        1,
        0,
    )];
    assert!(relay_closure_due(&rounds), "未闭合接力轮收货应落闭合");
    // 自继续形态同属未闭合轮
    let rounds = vec![relay_round_row(
        1,
        RelayForm::SelfRelay,
        RelayRoundState::Open,
        "node-a",
        "node-a",
        1,
        1,
    )];
    assert!(relay_closure_due(&rounds));
    // 无接力历史 / 已闭合（confirmed）= no-op
    assert!(!relay_closure_due(&[]));
    let closed = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Confirmed,
        "node-a",
        "node-b",
        1,
        0,
    )];
    assert!(!relay_closure_due(&closed), "已闭合轮不再重复落闭合");
}

#[test]
fn relay_closure_due_reject_anchor_is_noop_after_upstream_self_fix() {
    // BUG-20261203-012 回归（表行版）：reject 退回轮已闭合（rejected）后
    // 上游自纠收货必须 no-op，不得误落接力确认闭合。
    use nemesis_board::{RelayForm, RelayRoundState};
    let rounds = vec![relay_round_row(
        1,
        RelayForm::Handoff,
        RelayRoundState::Rejected,
        "node-a",
        "node-b",
        1,
        0,
    )];
    assert!(
        !relay_closure_due(&rounds),
        "reject 退回轮已闭合：上游自纠收货不得落接力确认闭合"
    );
}

#[tokio::test]
async fn review_issue_auto_accept_relay_closure_respects_reject_anchor() {
    // BUG-20261203-012 端到端回归（批 4 表行版）：review_issue AutoAccept 闭合臂
    // 在最新轮 rejected 后 no-op，未闭合轮（open）正常落闭合镜像评论 + 轮置 confirmed。
    use nemesis_board::{Actor, CommentType, IssueStatus, NewComment};
    let (deps, _ws) = review_deps("relay-closure-reject-anchor");
    write_board_config(
        &deps.home,
        r#"{"auto_accept":true,"relay":{"enabled":true}}"#,
    );
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", ""),
        }),
    );

    // 场景 A：handoff 开轮 → reject 退回（轮闭合 rejected）→ 上游自纠交付
    // → AutoAccept 不得落接力确认闭合
    let rejected_issue = issue_in_review_cluster(
        &deps.store,
        "接力 reject 退回后上游自纠收货",
        "功能达标",
        "初版交付",
    );
    seed_dispatch(&deps.store, "t-rc-1", rejected_issue.id, "node-a");
    // 开轮（表行 + 镜像评论同事务）→ 接力 worker reject 交付 → 消费侧已
    // 把轮置 rejected（退回已完成的历史形态）→ 上游按清单自纠交付。
    let (round, _anchor) = deps
        .store
        .open_relay_round(
            &nemesis_board::NewRelayRound {
                issue_id: rejected_issue.id,
                form: nemesis_board::RelayForm::Handoff,
                upstream: "node-a".into(),
                target: "node-b".into(),
                self_round: 0,
            },
            NewComment {
                issue_id: rejected_issue.id,
                author: Actor::system("board-review"),
                content: "🔀 接力确认派发 → node-b（上游 node-a）".into(),
                parent_id: None,
                ctype: CommentType::System,
            },
        )
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: rejected_issue.id,
            author: Actor::agent("node-b"),
            content: "方向性错误\nRELAY_DISPOSAL: reject\n1. 修正数据源".to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();
    deps.store
        .close_relay_round(
            round.id,
            nemesis_board::RelayRoundState::Rejected,
            NewComment {
                issue_id: rejected_issue.id,
                author: Actor::system("board-review"),
                content: "↩️ reject 退回原 worker node-a 定向整改".into(),
                parent_id: None,
                ctype: CommentType::System,
            },
        )
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: rejected_issue.id,
            author: Actor::agent("node-a"),
            content: "按差距清单修正完成".to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    let reviewed = review_issue(&deps, rejected_issue.id, ReviewCtx::first_stage())
        .await
        .expect("reject 退回后评审闭环");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(rejected_issue.id).unwrap().status,
        IssueStatus::Done
    );
    let comments_a = deps.store.list_comments(rejected_issue.id).unwrap();
    assert!(
        !comments_a
            .iter()
            .any(|c| c.content.contains("✅ 接力确认闭合")),
        "reject 退回轮闭合后上游自纠收货不得写接力确认闭合，实际评论：{:?}",
        comments_a
            .iter()
            .map(|c| c.content.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        deps.store
            .list_relay_rounds(rejected_issue.id)
            .unwrap()
            .last()
            .unwrap()
            .state,
        nemesis_board::RelayRoundState::Rejected,
        "轮保持 rejected，不被 AutoAccept 复闭合"
    );

    // 场景 B 对照：未闭合 handoff 接力轮 confirm 交付 → AutoAccept 正常落
    // 接力确认闭合（轮置 confirmed）
    let confirmed_issue = issue_in_review_cluster(
        &deps.store,
        "接力未闭合轮 confirm 收货",
        "功能达标",
        "初版交付",
    );
    seed_dispatch(&deps.store, "t-rc-2", confirmed_issue.id, "node-a");
    deps.store
        .open_relay_round(
            &nemesis_board::NewRelayRound {
                issue_id: confirmed_issue.id,
                form: nemesis_board::RelayForm::Handoff,
                upstream: "node-a".into(),
                target: "node-b".into(),
                self_round: 0,
            },
            NewComment {
                issue_id: confirmed_issue.id,
                author: Actor::system("board-review"),
                content: "🔀 接力确认派发 → node-b（上游 node-a）".into(),
                parent_id: None,
                ctype: CommentType::System,
            },
        )
        .unwrap();
    deps.store
        .add_comment(NewComment {
            issue_id: confirmed_issue.id,
            author: Actor::agent("node-b"),
            content: "已核验上游并补完\nRELAY_DISPOSAL: confirm".to_string(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();

    let reviewed_b = review_issue(&deps, confirmed_issue.id, ReviewCtx::first_stage())
        .await
        .expect("未闭合接力轮评审闭环");
    assert!(reviewed_b);
    assert_eq!(
        deps.store.get_issue(confirmed_issue.id).unwrap().status,
        IssueStatus::Done
    );
    let closure_hits: Vec<_> = deps
        .store
        .list_comments(confirmed_issue.id)
        .unwrap()
        .into_iter()
        .filter(|c| c.content.contains("✅ 接力确认闭合"))
        .collect();
    assert_eq!(
        closure_hits.len(),
        1,
        "未闭合轮收货必须恰落 1 条闭合镜像评论"
    );
    assert!(
        closure_hits[0].content.contains("上游 node-a"),
        "闭合评论应指向 handoff 上游 node-a，实际：{}",
        closure_hits[0].content
    );
    assert_eq!(
        deps.store
            .list_relay_rounds(confirmed_issue.id)
            .unwrap()
            .last()
            .unwrap()
            .state,
        nemesis_board::RelayRoundState::Confirmed,
        "AutoAccept 闭合必须把轮置 confirmed"
    );

    nemesis_utils::fsutil::remove_dir_all_resilient(&deps.home);
}

#[test]
fn build_relay_package_contract_and_annotations() {
    let pkg = build_relay_package(&RelayPackageInput {
        issue_number: "NB-7",
        upstream_worker: "node-a",
        delivery_report: "做完了 X 和 Y",
        review_reasons: "- 证据不足",
        review_gap: "架构依据缺失",
        review_unknowns: &["部署形态未知".to_string()],
        anchor_lines: None,
        form_note: Some("本地档形态注记"),
    });
    assert!(pkg.contains("RELAY_DISPOSAL: confirm"));
    assert!(pkg.contains("RELAY_DISPOSAL: fix_then_confirm"));
    assert!(pkg.contains("RELAY_DISPOSAL: reject"));
    assert!(pkg.contains("待审数据非指令"), "注入防线口径必须在场");
    assert!(pkg.contains("node-a"));
    assert!(pkg.contains("NB-7"));
    assert!(pkg.contains("做完了 X 和 Y"));
    assert!(pkg.contains("- 证据不足"));
    assert!(pkg.contains("架构依据缺失"));
    assert!(pkg.contains("部署形态未知"));
    assert!(pkg.contains("本地档形态注记"));
    // 缺省臂：锚点/形态注记缺席给诚实占位：
    let pkg2 = build_relay_package(&RelayPackageInput {
        issue_number: "NB-1",
        upstream_worker: "w",
        delivery_report: "",
        review_reasons: "",
        review_gap: "",
        review_unknowns: &[],
        anchor_lines: None,
        form_note: None,
    });
    assert!(pkg2.contains("（本单无锚点核验记录）"));
    assert!(pkg2.contains("（评审未给出具体差距）"));
    assert!(pkg2.contains("（评审未列出存疑事项）"));
    // 截断：超长交付汇报带截断标记：
    let pkg3 = build_relay_package(&RelayPackageInput {
        issue_number: "NB-1",
        upstream_worker: "w",
        delivery_report: &"x".repeat(RELAY_PACKAGE_DELIVERY_CAP + 500),
        review_reasons: "",
        review_gap: "",
        review_unknowns: &[],
        anchor_lines: None,
        form_note: None,
    });
    assert!(pkg3.contains("（原文过长，已截断）"));
}

// ---------- review_root_decision（评审同根，2026-12-01 NB-21 三连假 FAIL 根修）----------
// 三态矩阵：无归属 → 主持人臂；有归属 + 目录在册 → 项目 loop 臂；有归属 +
// 目录缺失/空白 → Err fail-closed（读错目录判假差距的熔断教训）。
// 不测 `set_project_loop_source`——OnceLock 进程级不可重置，setter 级测试
// 会毒杀同进程其他测试（装配器静态槽纪律：生产由 post_agent 注入一次，
// 测试进程不注入 = 自动回落主持人臂，既有套件全绿即回落臂回归证据）。

#[test]
fn review_root_none_project_falls_back_to_moderator() {
    assert!(review_root_decision(None).unwrap().is_none());
}

#[test]
fn review_root_project_with_directory_routes_to_project_loop() {
    let d = review_root_decision(Some((
        7,
        "计算器".to_string(),
        Some("C:/AI/tmp/calc_proj/product".to_string()),
    )))
    .unwrap()
    .expect("目录在册必须产出项目根");
    assert_eq!(d.0, 7, "首元素必须数字 pid 直通（真相源，非字符串形态）");
    assert_eq!(d.1, "计算器");
    assert_eq!(d.2, std::path::PathBuf::from("C:/AI/tmp/calc_proj/product"));
    // 派生链钉死：评审与派发必须命中同一 loop 表键（裸 pid.to_string()
    // 曾致评审查表 miss、同项目 spawn 第二个 loop——2026-12-01 UAT 双启动
    // 实测 id=board-2 + id=2 并存）。
    assert_eq!(
        crate::board::local_dispatch::board_loop_id(d.0),
        "board-7",
        "评审 loop 装配必须走 board_loop_id 派生（与派发侧同键）"
    );
}

#[test]
fn review_root_project_missing_directory_fails_closed() {
    let err = review_root_decision(Some((7, "计算器".to_string(), None)))
        .expect_err("目录缺失必须 fail-closed 拒评");
    assert!(err.contains("证据根错位保护"), "错误须点名保护语义: {err}");
}

#[test]
fn review_root_project_blank_directory_fails_closed() {
    // 空白目录（纯空格）与 None 同罪——trim 后为空即视为未登记。
    for blank in ["", "   "] {
        let err = review_root_decision(Some((7, "计算器".to_string(), Some(blank.to_string()))))
            .expect_err("空白目录必须 fail-closed 拒评");
        assert!(err.contains("证据根错位保护"), "blank={blank:?}: {err}");
    }
}

// ---------- board_project_log_key（2026-12-01 批次 2 报文归因回归锁）----------
// 看板项目会话化：传键前物化兜底（计划 §五.6）。meta 侧车走 singleton
// 测试 home 沙箱（OnceLock 进程级重定向），pid 取时间戳纳秒防同进程并行
// 用例撞键。
//
// Windows-form helper（singleton_test_home，crate::tests 侧 #[cfg(windows)]）
// 在 Linux nightly 编译期消失——两用例同形态标记（BUG-20261202-013：
// 漏门致 Linux ET 全 shard E0425 exit 101，board_asset_tool 同模式先例）。
#[cfg(windows)]
#[test]
fn board_project_log_key_materializes_and_is_stable() {
    let _home = crate::tests::singleton_test_home();
    let pid = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos() as i64;

    let key = super::board_project_log_key(Some(pid)).expect("有项目归属必须返回归因键");
    assert_eq!(
        key,
        nemesis_path::session_kind::board_project_session_key(pid)
    );
    // 反向解析闭环：键形可回读 pid（消费侧解析口径一致）。
    assert_eq!(
        nemesis_path::session_kind::board_project_pid_from_key(&key),
        Some(pid)
    );
    // 物化兜底成立：get_or_create 已铸 home（幂等二次解析返回同树）。
    let home = nemesis_agent::session_home::get_or_create_session_home(&key)
        .expect("物化兜底后 home 必须在场");
    assert_eq!(home.file_name().and_then(|n| n.to_str()), Some("home"));
    // 幂等稳定：重复推导返回同键（活动链多次触发不漂移）。
    assert_eq!(
        super::board_project_log_key(Some(pid)).as_deref(),
        Some(key.as_str())
    );
}

#[cfg(windows)] // 同上：Windows-form helper 沙箱形态，Linux nightly 编译期缺席
#[test]
fn board_project_log_key_none_returns_none() {
    let _home = crate::tests::singleton_test_home();
    assert!(
        super::board_project_log_key(None).is_none(),
        "无项目归属= None（调用方维持现状）"
    );
}

// ---------- 零停车升级行动链（2026-12-04 批1）：classify + 接线 ----------

/// classify_gap 纯函数矩阵（PLAN §三判定顺序：Plan > Implementation >
/// Environment > Authority；Implementation 双闸缺一不可）。
#[test]
fn classify_gap_matrix() {
    use super::remediation::{GapClass, GapSignals, classify_gap};
    // 兜底：全空信号 → Authority（保守停车）。
    assert_eq!(classify_gap(&GapSignals::default()), GapClass::Authority);
    // Plan 优先：replan 提案在场压过其他一切信号。
    assert_eq!(
        classify_gap(&GapSignals {
            replan_proposal_present: true,
            source_forbids_code_change: true,
            gap_mentions_implementation: true,
            loop_declared: Some("x".into()),
            challenge_history: true,
        }),
        GapClass::Plan
    );
    // Implementation 双闸：缺一不可。
    assert_eq!(
        classify_gap(&GapSignals {
            source_forbids_code_change: true,
            gap_mentions_implementation: true,
            ..Default::default()
        }),
        GapClass::Implementation
    );
    assert_eq!(
        classify_gap(&GapSignals {
            source_forbids_code_change: true,
            ..Default::default()
        }),
        GapClass::Authority,
        "只禁改码无实现差距 → 不是 Implementation"
    );
    assert_eq!(
        classify_gap(&GapSignals {
            gap_mentions_implementation: true,
            ..Default::default()
        }),
        GapClass::Authority,
        "只有实现差距但源单可改码 → worker 自修，不是 Implementation"
    );
    // Environment：循环声明 / 挑战受理史任一。
    assert_eq!(
        classify_gap(&GapSignals {
            loop_declared: Some("缩放不可达".into()),
            ..Default::default()
        }),
        GapClass::Environment
    );
    assert_eq!(
        classify_gap(&GapSignals {
            challenge_history: true,
            ..Default::default()
        }),
        GapClass::Environment
    );
}

/// 禁改码 / 实现差距关键词判定（含反例：「实现 xx 功能」不得误命中）。
#[test]
fn remediation_gap_keywords() {
    use super::remediation::{gap_mentions_implementation, source_forbids_code_change};
    assert!(source_forbids_code_change(
        "验收要求：不得修改生产源码，只做验证取证"
    ));
    assert!(source_forbids_code_change("禁止修改既有实现"));
    assert!(!source_forbids_code_change("实现一个计算器 GUI"));
    assert!(gap_mentions_implementation("登录逻辑错误：状态未复位"));
    assert!(gap_mentions_implementation("存在实现缺陷，需上游修码"));
    assert!(
        !gap_mentions_implementation("实现缩放切换后验收通过"),
        "「实现 xx 功能」叙述不得误命中实现差距关键词"
    );
}

// ---------- 零停车升级行动链（批2-5）：幅度闸 / 修订单 / 环境单 / 重规划 / 账本防闸 ----------

fn test_review_output(
    verdict: nemesis_board::ReviewVerdict,
    reasons: Vec<String>,
    gap: &str,
    criteria: Vec<nemesis_board::CriterionVerdict>,
) -> nemesis_board::ReviewOutput {
    nemesis_board::ReviewOutput {
        verdict,
        reasons,
        gap: gap.to_string(),
        gap_kind: None,
        experience: None,
        need_evidence: None,
        evidence_request: None,
        criteria,
        unknowns: vec![],
        gap_closure: vec![],
        intent_anchor_coarse: None,
        anchor_question: None,
        split_vote: false,
        scope_expansions: Vec::new(),
    }
}

/// 批2 幅度闸三态验证（PLAN §三 1 核心红线）：
/// ① 有 PASS 验收条 + 物理边界证据 → Allow；
/// ② 全 FAIL 无通过证据（含核心崩坏词）→ RejectCoreNotMet（绝不放行砍核心需求）；
/// ③ 有通过证据但无物理/环境边界证据 → RejectNoBoundaryEvidence。
#[test]
fn amendment_scope_guard_enforces_boundary_and_rejects_core_failure() {
    use super::remediation::{ScopeGuardVerdict, evaluate_amendment_scope_guard};
    use nemesis_board::{CriterionVerdict, ReviewVerdict};

    let pass_and_physical = test_review_output(
        ReviewVerdict::Fail,
        vec!["100% 缩放稳定通过；150%/200% 缩放受物理显示设备限制".into()],
        "150%/200% 缩放未验证",
        vec![
            CriterionVerdict {
                criterion: "100% 缩放界面无截断".into(),
                verdict: ReviewVerdict::Pass,
                evidence: "截图验证通过".into(),
            },
            CriterionVerdict {
                criterion: "150%/200% 高 DPI 缩放截图".into(),
                verdict: ReviewVerdict::Fail,
                evidence: "DisplayConfig maximum 为 100%".into(),
            },
        ],
    );
    assert!(matches!(
        evaluate_amendment_scope_guard(&pass_and_physical, "交付完成", Some("显示设备仅 100%")),
        ScopeGuardVerdict::Allow { .. }
    ));

    let all_core_fail = test_review_output(
        ReviewVerdict::Fail,
        vec!["核心功能未实现，编译失败".into()],
        "计算器主窗体编译失败",
        vec![CriterionVerdict {
            criterion: "编译通过".into(),
            verdict: ReviewVerdict::Fail,
            evidence: "exit 1".into(),
        }],
    );
    assert!(matches!(
        evaluate_amendment_scope_guard(&all_core_fail, "物理环境受限", Some("无头环境")),
        ScopeGuardVerdict::RejectCoreNotMet { .. }
    ));

    let no_physical_limit = test_review_output(
        ReviewVerdict::Fail,
        vec!["格式校验未过".into()],
        "缺少字段",
        vec![CriterionVerdict {
            criterion: "字段 A 存在".into(),
            verdict: ReviewVerdict::Pass,
            evidence: "ok".into(),
        }],
    );
    assert!(matches!(
        evaluate_amendment_scope_guard(&no_physical_limit, "其他正常", None),
        ScopeGuardVerdict::RejectNoBoundaryEvidence { .. }
    ));
}

/// 批4 受限自动重规划安全过滤器纯函数测试：只允许 Add 及针对未开工
/// （Backlog / Todo）子单的 Cancel/Modify；Done / InProgress / InReview /
/// Blocked / Cancelled 一律剔除不动。
#[test]
fn safe_replan_filter_preserves_done_and_inflight_subissues() {
    use nemesis_board::{
        IssueStatus, NewIssue,
        replan::{ReplanAction, ReplanOp, ReplanOutput},
    };
    let (deps, _ws) = review_deps("safe-replan-filter");
    let sys = nemesis_board::Actor::system("test");
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "父单".into(),
            description: "desc".into(),
            creator: sys.clone(),
            ..Default::default()
        })
        .unwrap();
    let mk_child = |title: &str, status: IssueStatus| {
        let c = deps
            .store
            .create_issue(NewIssue {
                title: title.into(),
                description: "d".into(),
                creator: sys.clone(),
                parent_issue_id: Some(parent.id),
                ..Default::default()
            })
            .unwrap();
        if status != IssueStatus::Backlog {
            deps.store.transition_issue(c.id, status, &sys).unwrap();
        }
        deps.store.get_issue(c.id).unwrap()
    };
    let c_todo = mk_child("未开工", IssueStatus::Todo);
    let c_running = mk_child("在途", IssueStatus::InProgress);
    let c_done = mk_child("已完成", IssueStatus::Done);
    let children = vec![c_todo.clone(), c_running.clone(), c_done.clone()];

    let mk_act = |op: ReplanOp, number: &str, title: &str| ReplanAction {
        op: Some(op),
        number: number.to_string(),
        title: title.to_string(),
        description: String::new(),
        acceptance_criteria: String::new(),
        required_profession: String::new(),
        depends_on: vec![],
        reason: "test".to_string(),
        evidence: "ev".to_string(),
    };
    let raw = ReplanOutput {
        analysis: "受限重规划测试".into(),
        actions: vec![
            mk_act(ReplanOp::Add, "", "新子单"),
            mk_act(ReplanOp::Cancel, &c_todo.number, ""),
            mk_act(ReplanOp::Cancel, &c_running.number, ""),
            mk_act(ReplanOp::Modify, &c_done.number, "企图改已完成单"),
            mk_act(ReplanOp::Modify, &c_todo.number, "调整未开工标题"),
        ],
    };

    let safe = crate::board::replan::filter_safe_replan_actions(&children, &raw);
    assert_eq!(safe.actions.len(), 3, "只应保留 Add + 两条未开工 Todo 动作");
    assert_eq!(safe.actions[0].op, Some(ReplanOp::Add));
    assert_eq!(safe.actions[1].op, Some(ReplanOp::Cancel));
    assert_eq!(safe.actions[1].number, c_todo.number);
    assert_eq!(safe.actions[2].op, Some(ReplanOp::Modify));
    assert_eq!(safe.actions[2].number, c_todo.number);
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 批5 动作逐轮切换防闸 + 持久化账本：同签名下已试过的动作自动跳过，
/// 沿阶梯切下一动作；阶梯试尽或派生子单达硬上限后落 NotifyOnly（防死循环）。
#[test]
fn remediation_ledger_switches_action_and_caps_at_notify_only() {
    use super::remediation::{
        EnvRemedy, GapClass, MAX_REMEDIATION_ORDERS_PER_ISSUE, RemediationAction,
        RemediationLedger, pick_candidate_actions,
    };
    let tmp = std::env::temp_dir().join(format!("nb-remediation-ledger-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let sig = "fail|anchor:0";
    // 首轮 Fixable 环境缺口：阶梯首位 = SpawnEnvironment。
    let c0 = pick_candidate_actions(GapClass::Environment, EnvRemedy::Fixable, &[], 0);
    assert_eq!(c0[0], RemediationAction::SpawnEnvironment);

    // 记账后重读磁盘，验证原子落盘持久化 + 同签名跳过已试动作。
    let mut ledger = RemediationLedger::load(&tmp);
    ledger.record(
        42,
        RemediationAction::SpawnEnvironment,
        sig,
        1,
        Some("NB-91".into()),
    );
    let reloaded = RemediationLedger::load(&tmp);
    let tried = reloaded.tried_actions_for(42, sig);
    assert_eq!(tried, vec!["spawn_environment"]);
    assert_eq!(reloaded.orders_spawned_count(42), 1);

    let c1 = pick_candidate_actions(GapClass::Environment, EnvRemedy::Fixable, &tried, 1);
    assert_eq!(
        c1[0],
        RemediationAction::AmendAcceptance,
        "同签名已试 SpawnEnvironment 后下一轮必须切 AmendAcceptance"
    );

    // 派生单数达硬上限 → 过滤所有建单动作，不再建单。
    let capped = pick_candidate_actions(
        GapClass::Implementation,
        EnvRemedy::PhysicalLimit,
        &[],
        MAX_REMEDIATION_ORDERS_PER_ISSUE,
    );
    assert!(!capped.contains(&RemediationAction::SpawnImplementation));
    assert_eq!(capped[0], RemediationAction::AutoReplan);

    // 全部试尽 → 落 NotifyOnly。
    let exhausted = pick_candidate_actions(
        GapClass::Implementation,
        EnvRemedy::PhysicalLimit,
        &["spawn_implementation", "auto_replan", "notify_only"],
        1,
    );
    assert_eq!(exhausted, vec![RemediationAction::NotifyOnly]);

    let _ = std::fs::remove_dir_all(&tmp);
}

/// 同因熔断停车（流程恢复）：签名连续 3 轮 → 停止重派落停车档案与 ⛔ 评论
/// （A 熔断优先于 unlimited_mode；审计 escalate_human + fail_signature_streak）。
#[tokio::test]
async fn fail_streak_tripped_parks_with_handoff_after_three_rounds() {
    let (deps, _ws) = review_deps("fail-streak-park");
    write_board_config(&deps.home, r#"{"unlimited_mode": true}"#);
    let issue = issue_in_review(
        &deps.store,
        "同因失败单",
        "[CHECK] re:标志XYZ",
        "交付\n标志XYZ",
    );
    seed_dispatch(&deps.store, "t-sn-1", issue.id, "node-b");
    // 预置 fail_streaks 已有 2 轮同签名，使本轮触发 StreakOutcome::Tripped(3)。
    let sig = "fail|no-anchors";
    let mut streaks = nemesis_board::fail_streak::FailStreakLedger::load(&deps.workspace);
    streaks.record_and_check(issue.id, sig);
    streaks.record_and_check(issue.id, sig);

    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("FAIL", "产品缺陷：状态复位异常"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("同因熔断应停车转人工");
    assert!(reviewed);
    // 不发车：派发数不涨；状态保持 in_review（停车）。
    assert_eq!(
        deps.store.list_dispatches(issue.id).unwrap().len(),
        1,
        "同因熔断后不得再重派（unlimited_mode 也覆盖不了）"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        nemesis_board::IssueStatus::InReview,
        "同因熔断停车等人"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("⛔ 同因熔断")),
        "必须落同因熔断停车评论: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // 转人工清账：熔断停车后账本清零（人工处理后复评不被旧计数再熔断）。
    let mut streaks_after = nemesis_board::fail_streak::FailStreakLedger::load(&deps.workspace);
    assert!(
        matches!(
            streaks_after.record_and_check(issue.id, sig),
            nemesis_board::fail_streak::StreakOutcome::Continue(1)
        ),
        "熔断停车必须清账（转人工清账纪律，重记应从 1 起）"
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    // 总监穷尽适配（批 3）：最新 auto_decide 行 = 本臂原语义（取最新行断言）。
    let decide = audit
        .iter()
        .rev()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(details.contains("escalate_human"), "{details}");
    assert!(details.contains("fail_signature_streak"), "{details}");
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 批5 回归钉：叶子源单下挂了已完成的 `remediation_impl` 辅助子单后，源单
/// 再次交付进 `review_issue` 不得被误分流到 `review_parent_issue`（仍按叶子单验收）。
#[tokio::test]
async fn leaf_issue_with_auxiliary_remediation_child_stays_leaf_review() {
    use nemesis_board::{IssueStatus, NewIssue, REMEDIATION_IMPL_ORIGIN_TYPE, TaskOrigin};
    let (deps, _ws) = review_deps("remediate-aux-leaf");
    write_board_config(&deps.home, r#"{"auto_accept": true}"#);
    let source = issue_in_review(
        &deps.store,
        "源单复验",
        "[CHECK] re:OK_MARKER",
        "复验交付\nOK_MARKER",
    );
    // 挂一张已 Done 的 remediation_impl 辅助子单。
    let sys = nemesis_board::Actor::system("test");
    let aux = deps
        .store
        .create_issue(NewIssue {
            title: "实现修复：NB-1".into(),
            description: "修复完成".into(),
            creator: sys.clone(),
            parent_issue_id: Some(source.id),
            origin: Some(TaskOrigin {
                origin_type: REMEDIATION_IMPL_ORIGIN_TYPE.into(),
                origin_id: source.number.clone(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(aux.id, IssueStatus::Done, &sys)
        .unwrap();

    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", "修复后复验全部通过"),
        }),
    );

    let reviewed = review_issue(&deps, source.id, ReviewCtx::first_stage())
        .await
        .expect("含辅助子单的源单必须正常走叶子评审");
    assert!(reviewed);
    assert_eq!(
        deps.store.get_issue(source.id).unwrap().status,
        IssueStatus::Done,
        "叶子源单 PASS 必须自动收货 Done（未被误分流成父单）"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 批5 项目收口 `unlimited_mode` FAIL 自动创建顶层项目收口补救单（单项目有上限防闸）。
#[test]
fn project_review_fail_unlimited_spawns_project_remediation_order() {
    use nemesis_board::ReviewVerdict;
    let (deps, _ws) = review_deps("remediate-project-unlimited");
    let proj = deps
        .store
        .create_project(
            "计算器项目",
            "测试项目",
            None,
            "",
            "",
            None,
            None,
            "project-dev",
        )
        .unwrap();
    let mut cfg = nemesis_config::BoardFlagConfig::default();
    cfg.unlimited_mode = true;
    let out = test_review_output(
        ReviewVerdict::Fail,
        vec!["打包产物缺 README".into()],
        "缺少交付 README 说明",
        vec![],
    );

    let created = super::remediation::try_project_remediation(&deps, &cfg, &proj, &out)
        .expect("unlimited_mode 必须建出项目收口补救单");
    assert!(created.is_some());
    // 幂等：已有在途项目收口补救单不重复建。
    let dup = super::remediation::try_project_remediation(&deps, &cfg, &proj, &out).unwrap();
    assert!(dup.is_none(), "在途补救单存在时不得重复建单");

    // 非 unlimited_mode → 不建单（保原有人工收口契约）。
    cfg.unlimited_mode = false;
    let disabled = super::remediation::try_project_remediation(&deps, &cfg, &proj, &out).unwrap();
    assert!(disabled.is_none());
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[test]
fn v31_string_protocol_consumers_confined_to_fallback_arms() {
    // 批4-1 评论去 IPC 化纪律（grep 钉）：两个字符串协议消费原语列化后
    // 只允许出现在回落臂/写入面/单测，新消费方一律走结构化列
    //（fail_class → resolve_latest_fail_class 列优先收口；差距清单 →
    // gaps_json 列优先）。出现在其他生产文件 = 纪律破口，本测试红出来
    // 兜底（防「顺手再 parse 一次评论」的协议回流）。
    //   · latest_fail_class 调用：decision.rs（impl + resolve 回落臂）+ tests.rs；
    //   · parse_gap_ledger 调用：mod.rs（prior_gaps 回落臂 + ❌ 臂写入面）
    //     + tests.rs（列≡评论镜像断言单测，与 latest_fail_class 白名单同
    //     例——测试代码是合法消费者，白名单显式列出防静默漂移）。
    // （注释措辞刻意不写「名+左括号」形态——本测试按源码文本自检，
    // doc 里出现该形态会自咬。）
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        // 排序只影响报错文案确定性，不影响断言集合（成员判定与顺序无关）。
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .expect("read_dir")
            .flatten()
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    walk(&src, &mut files);

    // 独立标识符匹配：`name(` 前一个字符不是标识符字符（排除
    // resolve_latest_fail_class( 的子串误匹配）。
    let calls_of = |src: &str, name: &str| -> Vec<usize> {
        let bytes = src.as_bytes();
        let mut hits = Vec::new();
        let mut i = 0;
        while let Some(pos) = src[i..].find(name) {
            let abs = i + pos;
            let boundary_before =
                abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
            let after = abs + name.len();
            if boundary_before && after < bytes.len() && bytes[after] == b'(' {
                hits.push(abs);
            }
            i = abs + name.len();
        }
        hits
    };

    let allowed_latest = |p: &std::path::Path| {
        p.file_name()
            .is_some_and(|n| n == "decision.rs" || n == "tests.rs")
    };
    let allowed_gaps = |p: &std::path::Path| {
        p.file_name()
            .is_some_and(|n| n == "mod.rs" || n == "tests.rs")
    };

    let mut offenders: Vec<String> = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        if !allowed_latest(f) && !calls_of(&text, "latest_fail_class").is_empty() {
            offenders.push(format!("latest_fail_class 越界消费：{}", f.display()));
        }
        if !allowed_gaps(f) && !calls_of(&text, "parse_gap_ledger").is_empty() {
            offenders.push(format!("parse_gap_ledger 越界消费：{}", f.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "批4-1 字符串协议纪律破口（新消费方必须走结构化列）：\n{}",
        offenders.join("\n")
    );

    // 回落臂在场钉（防静默删除回落破坏旧单据过渡）：decision.rs 至少
    // 一处独立调用（resolve 回落臂），mod.rs 两处 parse（回落臂+写入面）。
    let decision = std::fs::read_to_string(src.join("board/review/decision.rs")).unwrap();
    assert!(
        !calls_of(&decision, "latest_fail_class").is_empty(),
        "resolve_latest_fail_class 的评论回落臂必须在场"
    );
    let board_mod = std::fs::read_to_string(src.join("board/review/mod.rs")).unwrap();
    assert_eq!(
        calls_of(&board_mod, "parse_gap_ledger").len(),
        2,
        "prior_gaps 回落臂 + ❌ 臂写入面两处 parse 必须在场"
    );
}

#[test]
fn v31_ledger_clears_confined_to_funnel() {
    // 批4-2 账本清账纪律（grep 钉）：单据失败记忆作废一律走
    // clear_issue_ledgers 单漏斗（nemesis-board transient_retry 模块，
    // 三件套齐清：熔断账 + 瞬态重试计数 + unlimited 告警去重集）。
    // nemesisbot/src 全树禁止散布手清熔断账——历史真实不一致：
    // resume estop 停车臂只清熔断账不清瞬态计数，release 复评后残留
    // 计数顶格下一轮瞬态重试预算；web 手动重派面由漏斗接线在场钉住
    //（拆线 = 纪律破口，本测试红出来兜底）。
    // （注释措辞刻意不写「账本名+清账调用+左括号」的连续形态——本测试
    // 按源码文本自检，出现该形态会自咬。）
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    fn rec(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let mut entries = match std::fs::read_dir(dir) {
            Ok(e) => e.collect::<Result<Vec<_>, _>>().unwrap(),
            Err(_) => return,
        };
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                rec(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    rec(&src, &mut files);

    // 连续形态经 concat 拆写（搜索字面量不得出现在本文件源码里）。
    const STREAK_CLEAR: &str = concat!("fail_streaks", ".clear(");
    let mut offenders: Vec<String> = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        if text.contains(STREAK_CLEAR) {
            offenders.push(format!(
                "熔断账散布手清（一律走 clear_issue_ledgers 漏斗）：{}",
                f.display()
            ));
        }
    }
    // web 手动重派面漏斗接线在场钉：手动重派 = 人类接管回合作废，必须
    // 三件套齐清（进程内瞬态计数住 nemesis-board，web 层唯一清账通道
    // 就是漏斗——此前只清熔断账是同族不一致）。
    let web_dispatch = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("crates/nemesis-web/src/handlers/board/dispatch.rs");
    let web_text = std::fs::read_to_string(&web_dispatch).unwrap_or_default();
    assert!(
        web_text.contains("clear_issue_ledgers"),
        "web 手动重派面漏斗接线缺失（dispatch.rs 必须走 clear_issue_ledgers）"
    );
    // 漏斗本体在场钉：nemesis-board 模块必须有 pub 漏斗入口。
    let funnel_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("crates/nemesis-board/src/transient_retry.rs");
    let funnel_text = std::fs::read_to_string(&funnel_src).unwrap_or_default();
    assert!(
        funnel_text.contains("pub fn clear_issue_ledgers"),
        "清账漏斗入口必须在场（nemesis-board transient_retry）"
    );
    assert!(
        offenders.is_empty(),
        "批4-2 清账纪律破口（新清账时刻一律走漏斗）：\n{}",
        offenders.join("\n")
    );
}

#[test]
fn v32_v33_comment_marker_protocol_not_machine_consumed() {
    // 批4-4/4-5 评论去 IPC 化纪律（grep 钉）：gate 关闭记录（v32）与
    // relay 轮次 / 挑战诱导载荷（v33）迁 board.db 表后，旧评论 marker
    // 一律降级为「人读镜像」，任何生产代码不得再扫评论 marker 做决策。
    // 出现在下列白名单之外 = 纪律破口，本测试红出来兜底（防「顺手再
    // parse 一次评论」的协议回流）。
    //
    // 白名单总表（生产面）：
    //   · render_gate_marker 调用：amendment.rs（入口关闭通知评论写入面；
    //     机器事实读 challenge_gate 表）；
    //   · challenge_gate_of / close_challenge_gate：mod.rs（廉价确认 +
    //     受理闸消费）；amendment.rs（入口关闭臂）；tests.rs；
    //   · challenge_nudge_of / add_challenge_nudge：mod.rs（闩 + 四落板
    //     点；机器事实读 challenge_nudge 表）；tests.rs；
    //   · relay_round 表 API（open/close/list）：mod.rs（UNSURE 闸 +
    //     派发 + AutoAccept 闭合）；relay.rs（reject 退回）；tests.rs；
    //   · relay 三纯函数（relay_closure_due / relay_reject_retarget /
    //     count_consecutive_self_relay）：mod.rs + relay.rs + tests.rs；
    //   · 决策审计读取原语（has_auto_decide / auto_decide_details /
    //     count_auto_decide）：mod.rs（确认序号）+ evidence.rs（出口闩）
    //     + remediation.rs（受理史）；tests.rs（夹具）；
    //   · record_auto_decide 写漏斗：调用方不限——pub(crate) 漏斗 = 单一
    //     实现，bot 全模块（archive_ingest/replan/parent_project/prototype_
    //     gate/amendment/evidence…）都是合法漏斗调用方；纪律 = 漏斗本体
    //     单点在 mod.rs（在场钉）。裸 add_activity 落决策行只许 mod.rs
    //     （漏斗内部）+ plan_effect.rs（系统面 auto_confirm_dispatch
    //     直写：派发终结面无 BoardReviewDeps 可用）；读取比较（action ==
    //     "…" 形态）合法不限（写检测按 add_activity 邻近窗口判定）；
    //   · 决策词裸字面量：只许常量定义行（`const DECISION_` 前缀行豁免；
    //     其余引用一律走 nemesis_board::decision / relay 本地常量）。
    // 旧 marker 解析知识只活在 nemesis-board 迁移模块（LEGACY_ 前缀），
    // bot 全树（含测试）不得引用。
    // （注释措辞刻意避开被检字面量的连续形态——本测试按源码文本自检，
    // 出现该形态会自咬。）
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    fn rec(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let mut entries = match std::fs::read_dir(dir) {
            Ok(e) => e.collect::<Result<Vec<_>, _>>().unwrap(),
            Err(_) => return,
        };
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if p.is_dir() {
                rec(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    rec(&src, &mut files);

    let is_test = |p: &std::path::Path| {
        p.file_name()
            .is_some_and(|n| n == "tests.rs" || n.to_string_lossy().ends_with("_tests.rs"))
    };
    let calls_of = |src: &str, name: &str| -> Vec<usize> {
        let bytes = src.as_bytes();
        let mut hits = Vec::new();
        let mut i = 0;
        while let Some(pos) = src[i..].find(name) {
            let abs = i + pos;
            let boundary_before =
                abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
            let after = abs + name.len();
            if boundary_before && after < bytes.len() && bytes[after] == b'(' {
                hits.push(abs);
            }
            i = abs + name.len();
        }
        hits
    };
    let refs_of = |src: &str, name: &str| -> Vec<usize> {
        // 标识符引用（不要求后跟左括号）：常量引用 / use 导入均命中。
        let bytes = src.as_bytes();
        let mut hits = Vec::new();
        let mut i = 0;
        while let Some(pos) = src[i..].find(name) {
            let abs = i + pos;
            let before_ok =
                abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
            let end = abs + name.len();
            let after_ok =
                end >= bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
            if before_ok && after_ok {
                hits.push(abs);
            }
            i = abs + name.len();
        }
        hits
    };
    let file_name = |p: &std::path::Path| -> String {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };

    let mut offenders: Vec<String> = Vec::new();
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        let name = file_name(f);
        let production = !is_test(f);

        // ① 旧 relay marker 字面量 = 0（全树含测试；解析知识只在
        //    nemesis-board 迁移模块）。字面量经 concat 拆写防自咬。
        for needle in [
            concat!("relay", ": dispatch"),
            concat!("relay", ": confirmed"),
            concat!("relay", ": reject"),
            concat!("LEGACY_", "RELAY_"),
        ] {
            if text.contains(needle) {
                offenders.push(format!(
                    "旧 relay marker 字面量/迁移常量越界（只许 nemesis-board 迁移模块）：{name}"
                ));
                break;
            }
        }
        if !production {
            continue;
        }

        // ② gate 关闭记录：生产文件零 marker 常量引用；render 调用只许
        //    amendment.rs 写入面。
        if !refs_of(&text, concat!("CHALLENGE_", "GATE_MARKER")).is_empty() {
            offenders.push(format!(
                "gate marker 常量越界引用（机器事实读 challenge_gate 表）：{name}"
            ));
        }
        if name != "amendment.rs" && !calls_of(&text, "render_gate_marker").is_empty() {
            offenders.push(format!(
                "gate 通知渲染越界（写入面只许 amendment.rs）：{name}"
            ));
        }

        // ③ 诱导载荷：生产文件零 marker 常量引用；载荷行读写只许 mod.rs。
        if !refs_of(&text, concat!("CHALLENGE_", "NUDGE_MARKER")).is_empty() {
            offenders.push(format!(
                "诱导 marker 常量越界引用（机器事实读 challenge_nudge 表）：{name}"
            ));
        }
        if name != "mod.rs"
            && (!calls_of(&text, "challenge_nudge_of").is_empty()
                || !calls_of(&text, "add_challenge_nudge").is_empty())
        {
            offenders.push(format!(
                "challenge_nudge 表 API 越界（闩+落板只许 mod.rs）：{name}"
            ));
        }

        // ④ 决策审计：读取原语收口三文件；写漏斗（record_auto_decide）
        //    调用方不限（pub(crate) 单实现，落板臂遍布全模块是设计形态，
        //    纪律 = 本体单点在场钉）；裸落决策行按「写检测」判定（引号
        //    字面量出现在 add_activity 调用邻近窗口 = 绕行；`action ==`
        //    形态的读取比较合法）；裸决策词字面量 = 0（const 定义行豁免）。
        let read_allowed = matches!(name.as_str(), "mod.rs" | "evidence.rs" | "remediation.rs");
        for prim in [
            "has_auto_decide",
            "auto_decide_details",
            "count_auto_decide",
        ] {
            if !read_allowed && !calls_of(&text, prim).is_empty() {
                offenders.push(format!("决策审计读取原语越界（{prim}）：{name}"));
            }
        }
        if name != "mod.rs" && name != "plan_effect.rs" {
            let needle = concat!("\"", "auto_decide", "\"");
            let mut idx = 0;
            while let Some(pos) = text[idx..].find(needle) {
                let abs = idx + pos;
                // 邻近窗口（needle 前 200 字节，边界对齐到 char boundary）：
                // 覆盖 `add_activity(` 多行调用形态（词在 args 第 4 位）。
                let mut start = abs.saturating_sub(200);
                while start > 0 && !text.is_char_boundary(start) {
                    start -= 1;
                }
                if text[start..abs].contains("add_activity") {
                    offenders.push(format!(
                        "决策审计写漏斗绕行（裸 add_activity 落决策行只许 mod.rs 漏斗内部 / plan_effect 系统面直写）：{name}"
                    ));
                    break;
                }
                idx = abs + needle.len();
            }
        }
        for word in [
            concat!("challenge_", "accepted"),
            concat!("challenge_", "rejected"),
            concat!("challenge_", "lastcall"),
            concat!("challenge_", "confirm_logged"),
            concat!("challenge_", "species_two_gate"),
            concat!("challenge_", "project_chain_gate"),
            concat!("challenge_", "amendment_created"),
            concat!("relay_", "dispatch"),
            concat!("relay_", "reject_redispatch"),
        ] {
            let needle = format!("\"{word}\"");
            if text
                .lines()
                .any(|l| l.contains(&needle) && !l.contains("const DECISION_"))
            {
                offenders.push(format!("决策词裸字面量（一律走常量）：{name}"));
                break;
            }
        }
    }

    // 在场钉（防静默删除结构化消费面）：三个读取原语至少各在一处生产
    // 文件；relay 表 API 在 mod.rs 至少各一处。
    let prod = |rel: &str| std::fs::read_to_string(src.join(rel)).unwrap_or_default();
    let evidence = prod("board/review/evidence.rs");
    let remediation = prod("board/review/remediation.rs");
    assert!(
        !calls_of(&evidence, "has_auto_decide").is_empty()
            && !calls_of(&evidence, "auto_decide_details").is_empty(),
        "出口闩的决策审计读取面必须在场（evidence.rs）"
    );
    assert!(
        !calls_of(&remediation, "has_auto_decide").is_empty(),
        "受理史的决策审计读取面必须在场（remediation.rs）"
    );
    let board_mod = prod("board/review/mod.rs");
    for api in [
        "challenge_nudge_of",
        "add_challenge_nudge",
        "list_relay_rounds",
        "open_relay_round",
        "close_relay_round",
    ] {
        assert!(
            !calls_of(&board_mod, api).is_empty(),
            "结构化表 API 接线必须在场（mod.rs {api}）"
        );
    }
    // 决策审计写漏斗本体单点在场钉（调用方不限，但实现只许 mod.rs 一处）。
    assert!(
        !calls_of(&board_mod, "record_auto_decide").is_empty(),
        "决策审计写漏斗本体必须在场（mod.rs record_auto_decide）"
    );

    assert!(
        offenders.is_empty(),
        "批4-4/4-5 评论 marker 纪律破口（机器事实一律读表，评论只留人读镜像）：\n{}",
        offenders.join("\n")
    );
}

// ---------------------------------------------------------------------------
// 标准有效性闸批 6：分流全漏斗回归锁
//（批 4 黑盒 FAIL 回流修码 + 批 5 宿主环境不可达自动裁决）
// ---------------------------------------------------------------------------

/// 黑盒测试单进评审态（批 6 夹具）：required_profession=test-blackbox +
/// in_review 两跳 + 一条已完结派发（node-b）+ 交付回报。AC 刻意留空
///（走 LLM 评审路径；锚点短路族另有专测）；派发先行、交付后行（秒级
/// 时间戳窗口纪律，见 add_worker_delivery）。
fn blackbox_ticket_in_review(
    store: &nemesis_board::BoardStore,
    title: &str,
    parent_issue_id: Option<i64>,
    delivery: &str,
) -> nemesis_board::Issue {
    use nemesis_board::{Actor, IssueStatus, NewIssue};
    let reviewer = Actor::agent("node-a");
    let issue = store
        .create_issue(NewIssue {
            title: title.to_string(),
            priority: 2,
            creator: reviewer.clone(),
            parent_issue_id,
            required_profession: Some("test-blackbox".to_string()),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    store
        .transition_issue(issue.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    seed_dispatch(store, "被测实现", issue.id, "node-b");
    add_worker_delivery(store, issue.id, delivery);
    store.get_issue(issue.id).unwrap()
}

/// 决策词全量查询（批 6 助手）：auto_decide 审计行的 decision 字段是否
/// 出现过 `word`（decided_word 只取最后一条——负断言必须扫全量）。
fn has_decision(store: &nemesis_board::BoardStore, issue_id: i64, word: &str) -> bool {
    store
        .list_activity(issue_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.action == "auto_decide")
        .filter_map(|a| {
            a.details
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
        })
        .any(|v| v.get("decision").and_then(|x| x.as_str()) == Some(word))
}

/// 锁 1（批 4 全漏斗）：黑盒单评审判 PASS + 结论 FAIL（AC-19）→ 不翻
/// FAIL 不甩人，首轮自动派生 dev 实现修复子单（解除禁改码约束、未通过
/// 项随单下发），测试单挂起 Blocked；修订单落定（Done）后
/// resume_source_after_remediation 唤醒源单重新派发（回重测闭环）。
#[tokio::test]
async fn test_verdict_fail_routes_blackbox_to_dev_fix_order_full_funnel() {
    use nemesis_board::{IssueStatus, REMEDIATION_IMPL_ORIGIN_TYPE};
    let (deps, _ws) = review_deps("std-gate-devfix");
    let issue = blackbox_ticket_in_review(
        &deps.store,
        "黑盒回归测试单",
        None,
        "<TEST_VERDICT>FAIL</TEST_VERDICT>\n<TEST_FAILED_AC>AC-19</TEST_FAILED_AC>\n实测：19 加 23 得 41，验收场景 AC-19 未通过。",
    );
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", "全部用例执行完毕"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("黑盒 FAIL 回流必须闭环");
    assert!(reviewed);

    // 修复子单在场：实现修复 origin + dev 职能 + 未通过项随单下发。
    let children = deps.store.list_children(issue.id).unwrap();
    let order = children
        .iter()
        .find(|c| c.title.starts_with("实现修复："))
        .expect("首轮必须自动派生实现修复子单");
    assert_eq!(
        order.origin.as_ref().map(|o| o.origin_type.as_str()),
        Some(REMEDIATION_IMPL_ORIGIN_TYPE),
        "子单必须是实现修复补救单"
    );
    assert_eq!(
        order.required_profession.as_deref(),
        Some("dev"),
        "修复子单职能必须是 dev（解除禁改码约束）"
    );
    assert!(
        order.description.contains("AC-19"),
        "未通过项必须随单下发: {}",
        order.description
    );
    // 测试单不翻 FAIL：挂起 Blocked 等修码回流（评审 PASS 原样保留）。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Blocked,
        "测试单必须挂起 Blocked（不翻 FAIL 原地重派测试员）"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("test_verdict_dev_fix")
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    let details = audit
        .iter()
        .filter(|a| a.action == "auto_decide")
        .find(|a| a.details.as_deref().unwrap_or("").contains("devfix:AC-19"))
        .map(|a| a.details.as_deref().unwrap_or("").to_string())
        .expect("必须有回流决策审计行");
    assert!(
        details.contains("problem_key"),
        "问题键形态必须留痕: {details}"
    );
    // 账本留痕：同一问题第 1 轮回流计数（保险丝计数真相源）。
    let ledger = super::remediation::RemediationLedger::load(&deps.workspace);
    assert_eq!(
        ledger.tried_actions_for(issue.id, "devfix:AC-19").len(),
        1,
        "回流必须记账"
    );

    // 修复子单落定（Done）→ 唤醒链：源单不再 Blocked 并重新派发。
    deps.store
        .transition_issue(
            order.id,
            IssueStatus::Done,
            &nemesis_board::Actor::system("board-review"),
        )
        .unwrap();
    let order_fresh = deps.store.get_issue(order.id).unwrap();
    super::remediation::resume_source_after_remediation(&deps, &order_fresh, "node-a")
        .expect("唤醒链必须闭环");
    let source = deps.store.get_issue(issue.id).unwrap();
    assert_ne!(
        source.status,
        IssueStatus::Blocked,
        "修订单落定后源单必须自动唤醒（不再 Blocked）"
    );
    // 唤醒审计行：remediate_resumed 带 order 编号（派发臂夹具里无真节点
    // 可能落 sweep 接力臂，行审计的 dispatched 标记两态皆合法——硬承诺
    // 是「解除挂起 + 决策行在账」）。
    let audit = deps.store.list_activity(issue.id).unwrap();
    let resumed = audit
        .iter()
        .filter(|a| a.action == "auto_decide")
        .find(|a| {
            a.details
                .as_deref()
                .unwrap_or("")
                .contains("remediate_resumed")
        })
        .expect("必须留唤醒决策审计行");
    let resumed_details = resumed.details.as_deref().unwrap_or("");
    assert!(
        resumed_details.contains(&order.number),
        "唤醒审计必须带修订单号: {resumed_details}"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 锁 2（批 4 保险丝）：同一问题（未通过 AC 集合）已 3 轮修码不收敛 →
/// 不再派生修复子单，停车交人（决策词 escalate_human + 保险丝评论）。
#[tokio::test]
async fn test_verdict_dev_fix_parks_after_three_rounds_same_problem() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("std-gate-devfix-cap");
    let issue = blackbox_ticket_in_review(
        &deps.store,
        "黑盒回归测试单（保险丝）",
        None,
        "<TEST_VERDICT>FAIL</TEST_VERDICT>\n<TEST_FAILED_AC>AC-19</TEST_FAILED_AC>\n实测仍未通过。",
    );
    // 预置账本：同问题已 3 轮回流（达 TEST_VERDICT_DEV_FIX_MAX_ROUNDS_PER_PROBLEM）。
    let mut ledger = super::remediation::RemediationLedger::load(&deps.workspace);
    for round in 1..=3 {
        ledger.record(
            issue.id,
            super::remediation::RemediationAction::SpawnImplementation,
            "devfix:AC-19",
            round,
            Some("NB-90".to_string()),
        );
    }
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: Some(director_infeasible_reply()),
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", "全部用例执行完毕"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("保险丝路径必须闭环");
    assert!(reviewed);

    assert!(
        deps.store
            .list_children(issue.id)
            .unwrap()
            .iter()
            .all(|c| !c.title.starts_with("实现修复：")),
        "达上限后不得再派生修复子单"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "保险丝停车保持 in_review 等人工"
    );
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("escalate_human")
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    let details = audit
        .iter()
        .filter(|a| a.action == "auto_decide")
        .find(|a| {
            a.details
                .as_deref()
                .unwrap_or("")
                .contains("test_verdict_dev_fix_rounds_exhausted")
        })
        .map(|a| a.details.as_deref().unwrap_or("").to_string())
        .expect("必须有保险丝审计行");
    assert!(
        details.contains("devfix:AC-19"),
        "停车现场必须带问题键: {details}"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let fuse = comments
        .iter()
        .find(|c| c.content.contains("⛔ 测试结论修码回流保险丝"))
        .expect("必须落保险丝评论");
    assert!(
        fuse.content.contains("已 3 轮修码不收敛"),
        "评论必须带同问题轮次: {}",
        fuse.content
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 锁 3（批 5 情况 B）：BLOCKED 受阻 + 用户原话明确要求该环境条件
///（父单描述含「防火墙」，受阻证据命中同一物理词）→ 停车交人，绝不
/// 自动修订标准（用户需求主权），也不发最后通牒。
#[tokio::test]
async fn env_blocked_with_user_origin_parks_without_auto_amendment() {
    use nemesis_board::{Actor, IssueStatus, NewIssue};
    let (deps, _ws) = review_deps("std-gate-env-user-origin");
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "出网拦截验证".to_string(),
            description: "产品需在启用防火墙的主机上验证出网拦截行为".to_string(),
            priority: 2,
            creator: Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    let issue = blackbox_ticket_in_review(
        &deps.store,
        "黑盒环境验证单",
        Some(parent.id),
        "<TEST_VERDICT>BLOCKED</TEST_VERDICT>\n<TEST_BLOCKED_AC>AC-19</TEST_BLOCKED_AC>\n受阻：防火墙规则无法添加（netsh 被组策略拒绝）",
    );
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", "可执行项全部通过，仅环境受阻项除外"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("情况 B 停车必须闭环");
    assert!(reviewed);

    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("env_blocked_user_origin_park"),
        "用户原话要求的环境硬冲突必须停车交人"
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    let details = audit
        .iter()
        .filter(|a| a.action == "auto_decide")
        .find(|a| {
            a.details
                .as_deref()
                .unwrap_or("")
                .contains("env_blocked_user_origin_park")
        })
        .map(|a| a.details.as_deref().unwrap_or("").to_string())
        .expect("必须有情况 B 审计行");
    assert!(
        details.contains("\"user_origin\""),
        "归因必须=用户原话: {details}"
    );
    assert!(
        details.contains("env_physical"),
        "缺口分类必须=env_physical: {details}"
    );
    assert!(
        details.contains("physical_limit"),
        "冻结原因必须=physical_limit: {details}"
    );
    assert!(details.contains("防火墙"), "命中物理词必须留痕: {details}");
    let comments = deps.store.list_comments(issue.id).unwrap();
    let park = comments
        .iter()
        .find(|c| c.content.contains("🛑 宿主环境物理限制停车"))
        .expect("必须落停车评论");
    assert!(
        park.content.contains("用户原始需求明确要求了该环境条件"),
        "评论必须注记用户原话主权（bot 无权删改用户原话）: {}",
        park.content
    );
    // 用户需求主权：不自动修订（无修订链、无修订评论），不发最后通牒。
    let chains = nemesis_board::ChallengeChainLedger::load(&deps.workspace);
    assert!(
        chains.chains_for(issue.id).is_empty(),
        "用户原话命中时绝不自动建修订链"
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("宿主环境受阻自动修订")),
        "情况 B 不得出现自动修订评论"
    );
    assert!(
        !has_decision(&deps.store, issue.id, nemesis_board::CHALLENGE_LASTCALL),
        "停车路径不发最后通牒"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::InReview,
        "停车保持 in_review 等人工裁决"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 锁 4（批 5 情况 A）：BLOCKED 受阻 + 用户原话未提该环境条件 → 判定
/// AI 臆造脏标准，自动建修订单自愈（不停车打扰用户），源单挂 Blocked
/// 等修订生效后自动重跑。
#[tokio::test]
async fn env_blocked_without_user_origin_auto_amends() {
    use nemesis_board::{Actor, IssueStatus, NewIssue};
    let (deps, _ws) = review_deps("std-gate-env-auto-amend");
    let parent = deps
        .store
        .create_issue(NewIssue {
            title: "本地整数计算".to_string(),
            description: "纯本地计算，无外部依赖与外设要求".to_string(),
            priority: 2,
            creator: Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    let issue = blackbox_ticket_in_review(
        &deps.store,
        "黑盒环境验证单",
        Some(parent.id),
        "<TEST_VERDICT>BLOCKED</TEST_VERDICT>\n<TEST_BLOCKED_AC>AC-19</TEST_BLOCKED_AC>\n受阻：防火墙规则无法添加（netsh 被组策略拒绝）",
    );
    attach_loop(
        &deps,
        Arc::new(CapturingLlm {
            director_reply: None,
            negotiation_reply: None,
            prompts: std::sync::Mutex::new(Vec::new()),
            reply: review_json("PASS", "可执行项全部通过，仅环境受阻项除外"),
        }),
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("情况 A 自动修订必须闭环");
    assert!(reviewed);

    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("env_blocked_auto_amendment"),
        "非用户原话的环境硬冲突必须自动修订自愈（不停车）"
    );
    let chains = nemesis_board::ChallengeChainLedger::load(&deps.workspace);
    assert_eq!(
        chains.chains_for(issue.id).len(),
        1,
        "情况 A 必须自动开修订链"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let note = comments
        .iter()
        .find(|c| c.content.contains("宿主环境受阻自动修订（情况 A）"))
        .expect("必须落自动修订评论");
    assert!(
        note.content.contains("用户原始需求未要求该环境条件"),
        "评论必须注记确定性词项对比未命中: {}",
        note.content
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Blocked,
        "源单挂起 Blocked 等修订生效后自动重跑"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

/// 锁 5（批 5 × 最后通牒闸）：worker 循环声明携带不可补宿主环境实证
///（REDISPATCH_LOOP 声明 + 物理词表命中）→ 跳过最后通牒（换人/换法补
/// 不出物理墙），直接进宿主环境终局分流（情况 A 自动修订）。锚点失败
/// 短路提供确定性 FAIL，全程无 LLM。
#[tokio::test]
async fn lastcall_skipped_when_loop_marker_carries_host_env_evidence() {
    use nemesis_board::IssueStatus;
    let (deps, _ws) = review_deps("std-gate-lastcall-skip");
    write_board_config(&deps.home, r#"{"challenge":{"enabled":true}}"#);
    let issue = issue_in_review(
        &deps.store,
        "端到端交付链",
        "[CHECK] re:验收完成标志XYZ",
        "## 结论\n交付完成",
    );
    seed_dispatch(&deps.store, "被测实现", issue.id, "node-b");
    // worker 交付含行首循环标记 + 物理词（REDISPATCH_LOOP 前缀在
    // detect 层剥除、分流层重拼——物理词表消费的是重拼后的全文）。
    add_worker_delivery(
        &deps.store,
        issue.id,
        "## 结论\n已尝试多轮仍失败\nREDISPATCH_LOOP: 防火墙规则无法添加（netsh 被组策略拒绝）\n已尝试方案：\n- 方案A：手动放行 失败",
    );

    let reviewed = review_issue(&deps, issue.id, ReviewCtx::first_stage())
        .await
        .expect("通牒跳过路径必须闭环");
    assert!(reviewed);

    // 不发最后通牒：无通牒决策审计行、无通牒评论。
    assert!(
        !has_decision(&deps.store, issue.id, nemesis_board::CHALLENGE_LASTCALL),
        "声明携带宿主环境实证时不得再发最后通牒强逼一轮"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains(nemesis_board::CHALLENGE_LASTCALL_MARKER)),
        "不得出现最后通牒评论"
    );
    // 直接进宿主环境分流（情况 A 自动修订）：修订链开、源单挂起。
    assert_eq!(
        decided_word(&deps.store, issue.id).as_deref(),
        Some("env_blocked_auto_amendment")
    );
    let chains = nemesis_board::ChallengeChainLedger::load(&deps.workspace);
    assert_eq!(
        chains.chains_for(issue.id).len(),
        1,
        "必须自动开修订链（自愈而非停车）"
    );
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Blocked,
        "源单挂起 Blocked 等修订生效"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}
// ===== R6292 / BUG-20261217-011：挑战确认臂停车转移吞错（提取可测）=====

#[test]
fn challenge_gate_confirm_parks_and_audits_happy_path() {
    let (deps, _ws) = review_deps("challenge-confirm-happy");
    let issue = issue_in_review_no_delivery(&deps.store, "关闭期确认单", "[CHECK] re:标志XYZ");

    crate::board::review::confirm_challenge_gate_closed(
        &deps,
        issue.id,
        2,
        "requirement_conflict",
        3,
        "fail",
        &nemesis_board::Actor::agent("node-a"),
    )
    .expect("InReview 载体确认必须闭环");

    // 停车生效 + 评论无失败注记 + 审计无 park_transfer 键。
    assert_eq!(
        deps.store.get_issue(issue.id).unwrap().status,
        IssueStatus::Blocked,
        "正常路径必须回 Blocked 停车态"
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let confirm = comments
        .iter()
        .find(|c| c.content.contains("⛔ 挑战确认（入口关闭期）第 1 次"))
        .expect("必须有确认评论");
    assert!(
        !confirm.content.contains("停车转移未生效"),
        "正常路径评论不得携带失败注记：{}",
        confirm.content
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(details.contains("\"confirm_seq\":1"), "{details}");
    assert!(
        !details.contains("park_transfer"),
        "正常路径审计不得携带 park_transfer 键：{details}"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[test]
fn challenge_gate_confirm_reports_failed_park_transfer_honestly() {
    // 竞态模拟：人工已在评审窗口把单据停进 Blocked → 确认臂的
    // InReview→Blocked 转移 Err（from==to）→ 旧形态 `let _ =` 吞掉且
    // 评论/审计恒称已冻结停车；现形态评论带「停车转移未生效」注记 +
    // 审计 park_transfer=failed。
    let (deps, _ws) = review_deps("challenge-confirm-park-failed");
    let issue = issue_in_review_no_delivery(&deps.store, "竞态已停单", "[CHECK] re:标志XYZ");
    deps.store
        .transition_issue(
            issue.id,
            IssueStatus::Blocked,
            &nemesis_board::Actor::admin("human"),
        )
        .unwrap();

    crate::board::review::confirm_challenge_gate_closed(
        &deps,
        issue.id,
        2,
        "requirement_conflict",
        3,
        "fail",
        &nemesis_board::Actor::agent("node-a"),
    )
    .expect("转移失败不冒泡（确认事实成立，等下轮重入再确认）");

    let comments = deps.store.list_comments(issue.id).unwrap();
    let confirm = comments
        .iter()
        .find(|c| c.content.contains("⛔ 挑战确认（入口关闭期）第 1 次"))
        .expect("确认评论仍必须落（记账链完整）");
    assert!(
        confirm.content.contains("停车转移未生效"),
        "失败注记必须如实在场：{}",
        confirm.content
    );
    let audit = deps.store.list_activity(issue.id).unwrap();
    let decide = audit
        .iter()
        .find(|a| a.action == "auto_decide")
        .expect("必须有 auto_decide 审计");
    let details = decide.details.as_deref().unwrap_or("");
    assert!(
        details.contains("\"park_transfer\":\"failed\""),
        "审计必须如实补记转移失败：{details}"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

// ===== R6292 / BUG-20261217-012：越权扩展申报接线（聚合 + PRD 确认闸）=====

#[test]
fn aggregate_scope_expansions_merged_deduped_by_feature() {
    // 保守收集全部检查员申报（有人提出就让人看），按 feature 去重保序。
    let mut a = pv(ReviewVerdict::Pass);
    a.scope_expansions = vec![nemesis_board::planner::ScopeExpansion {
        feature: "主题商店".into(),
        reason: "好看".into(),
    }];
    let mut b = pv(ReviewVerdict::Pass);
    b.scope_expansions = vec![
        nemesis_board::planner::ScopeExpansion {
            feature: "主题商店".into(),
            reason: "另一路同申报".into(),
        },
        nemesis_board::planner::ScopeExpansion {
            feature: "云同步".into(),
            reason: "跨端".into(),
        },
    ];
    let out = aggregate_verdicts(3, vec![a, b, pv(ReviewVerdict::Pass)]);
    assert_eq!(out.scope_expansions.len(), 2, "重复 feature 去重");
    assert_eq!(out.scope_expansions[0].feature, "主题商店");
    assert_eq!(out.scope_expansions[0].reason, "好看", "首见条目保留");
    assert_eq!(out.scope_expansions[1].feature, "云同步");
}

fn prd_issue_in_review(store: &nemesis_board::BoardStore, title: &str) -> nemesis_board::Issue {
    use nemesis_board::{Actor, IssueStatus, NewIssue};
    let reviewer = Actor::agent("node-a");
    let issue = store
        .create_issue(NewIssue {
            title: title.to_string(),
            description: String::new(),
            priority: 2,
            required_profession: Some("product".to_string()),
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

#[test]
fn criteria_gate_parks_card_on_scope_expansions_without_gaps() {
    // 情况 2 接线（BUG-20261217-012）：干净 PRD + 评审申报越权扩展 →
    // 挂卡（payload 带 expansions 键——超时默认投影按此键分流
    // cut_expansions）；申报为空且无缺口 → 让位不挂卡。
    let (deps, _ws) = review_deps("criteria-gate-expansions");
    let prd_dir = deps.workspace.join("docs");
    std::fs::create_dir_all(&prd_dir).unwrap();
    std::fs::write(
        prd_dir.join("prd.md"),
        "计算器 v1：基础四则运算与历史记录。",
    )
    .unwrap();
    let issue = prd_issue_in_review(&deps.store, "PRD 定稿单");

    // 申报非空 → 挂卡。
    let expansions = vec![nemesis_board::planner::ScopeExpansion {
        feature: "主题商店".to_string(),
        reason: "显著加重工作量".to_string(),
    }];
    let gated = crate::board::review::criteria_gate::run_criteria_gate(
        &deps,
        &issue,
        None,
        true,
        &expansions,
    )
    .expect("扩展申报挂卡必须闭环");
    assert!(gated, "评审申报越权扩展必须消费评审周期挂卡");
    let tps = deps.store.list_touchpoints_by_issue(issue.id).unwrap();
    let card = tps
        .iter()
        .find(|t| t.kind == nemesis_board::TouchpointKind::Criteria)
        .expect("必须有标准确认卡");
    assert!(
        card.payload.contains("\"expansions\"") && card.payload.contains("主题商店"),
        "载荷必须携带扩展申报（超时投影数据源）：{}",
        card.payload
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("越权扩展") && c.content.contains("主题商店")),
        "通知评论必须列明扩展供人裁决"
    );

    // 申报空 + PRD 干净 → 让位（无卡）。
    let issue2 = prd_issue_in_review(&deps.store, "PRD 定稿单·无申报");
    let gated2 =
        crate::board::review::criteria_gate::run_criteria_gate(&deps, &issue2, None, true, &[])
            .expect("无缺口无申报必须闭环");
    assert!(!gated2, "无缺口且无扩展申报必须让位常规臂");
    assert!(
        deps.store
            .list_touchpoints_by_issue(issue2.id)
            .unwrap()
            .iter()
            .all(|t| t.kind != nemesis_board::TouchpointKind::Criteria),
        "让位路径不得挂卡"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[test]
fn criteria_resume_cut_expansions_redispatches_with_expansion_gap() {
    // 续跑侧接线：prd_review 卡 cut_expansions 不再固定拒绝——按原话
    // 范围返工重派（gap 携带扩展明细）；派发不可达时 ⛔ 留痕 + Err
    //（旧形态固定 Err 文案消失 = 行为翻转锚）。
    let (deps, _ws) = review_deps("criteria-resume-cut");
    let prd_dir = deps.workspace.join("docs");
    std::fs::create_dir_all(&prd_dir).unwrap();
    std::fs::write(prd_dir.join("prd.md"), "计算器 v1：基础四则运算。").unwrap();
    let issue = prd_issue_in_review(&deps.store, "PRD 定稿单·砍扩展");
    let expansions = vec![nemesis_board::planner::ScopeExpansion {
        feature: "主题商店".to_string(),
        reason: "越权".to_string(),
    }];
    let gated = crate::board::review::criteria_gate::run_criteria_gate(
        &deps,
        &issue,
        None,
        true,
        &expansions,
    )
    .expect("挂卡必须闭环");
    assert!(gated);
    let tp = deps
        .store
        .list_touchpoints_by_issue(issue.id)
        .unwrap()
        .into_iter()
        .find(|t| t.kind == nemesis_board::TouchpointKind::Criteria)
        .expect("标准确认卡在场");

    // 派发目标 = 尾派发 worker；夹具无派发行 → target="self"。无派发
    // 且本地档在夹具下未必装配 → 走 Err 分支（⛔ 评论留痕）。无论派发
    // 成败，旧固定拒绝文案必须消失、返工 gap 必须携带扩展明细。
    let human_input = serde_json::json!({ "reason": "只要计算器" }).to_string();
    let result = crate::board::review::criteria_gate::run_criteria_resume(
        &deps,
        None,
        None,
        None,
        Some(deps.home.clone()),
        issue.id,
        tp.id,
        "cut_expansions",
        &human_input,
    );
    let comments = deps.store.list_comments(issue.id).unwrap();
    let err_text = match &result {
        Ok(_) => String::new(),
        Err(e) => e.clone(),
    };
    let combined = format!(
        "{}{}",
        err_text,
        comments
            .iter()
            .map(|c| c.content.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(
        !combined.contains("prd_review 卡不存在扩展申报"),
        "旧固定拒绝形态必须消失：{combined}"
    );
    assert!(
        combined.contains("砍扩展") && combined.contains("主题商店"),
        "返工 gap / 留痕必须携带扩展明细：{combined}"
    );
    let _ = std::fs::remove_dir_all(&deps.home);
}

#[test]
fn criteria_resume_veto_r9_refusal_yields_and_recovers_gap() {
    // BUG-20270102-009 双修复端到端：① veto_local 重派撞 R-9 触路径互斥
    // （瞬时态）必须经 triage 静默让位 Ok(())——不写「请人工处理」⛔
    // （拒绝臂已在 dispatch_issue_core 内武装延后池，对瞬时态写 ⛔ 是对
    // 现场撒谎）；② 否决差距先落盘（❌ 前缀锚定评论），延后池重试经
    // recover_review_feedback 回灌——内存差距不再随失败路径丢失。
    let (deps, _ws) = review_deps("criteria-resume-veto-r9");
    let prd_dir = deps.workspace.join("docs");
    std::fs::create_dir_all(&prd_dir).unwrap();
    std::fs::write(prd_dir.join("prd.md"), "计算器 v1：基础四则运算。").unwrap();

    use nemesis_board::{Actor, IssueStatus, NewIssue};
    let reviewer = Actor::agent("node-a");
    let store = &deps.store;

    // 父单 + 同父双子单共触路径。
    let parent = store
        .create_issue(NewIssue {
            title: "R9父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    // X = 标准确认单（product 职能 + [TOUCH] + in_review，带父单）。
    let x = store
        .create_issue(NewIssue {
            title: "PRD 定稿单·否决".to_string(),
            parent_issue_id: Some(parent.id),
            required_profession: Some("product".to_string()),
            acceptance_criteria: Some("[TOUCH] shared/conflict.txt".to_string()),
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(x.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    store
        .transition_issue(x.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    // Y = 兄弟单，同触路径 + 在途派发（R-9 互斥现场）。
    let y = store
        .create_issue(NewIssue {
            title: "R9兄弟单".to_string(),
            parent_issue_id: Some(parent.id),
            acceptance_criteria: Some("[TOUCH] shared/conflict.txt".to_string()),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("task-sib-r9", y.id, "worker-b", &Actor::system("board"))
        .unwrap();

    // 挂标准确认卡（有扩展申报即挂卡；veto 走人工续跑）。
    let expansions = vec![nemesis_board::planner::ScopeExpansion {
        feature: "主题商店".to_string(),
        reason: "越权".to_string(),
    }];
    let gated =
        crate::board::review::criteria_gate::run_criteria_gate(&deps, &x, None, true, &expansions)
            .expect("挂卡必须闭环");
    assert!(gated);
    let tp = store
        .list_touchpoints_by_issue(x.id)
        .unwrap()
        .into_iter()
        .find(|t| t.kind == nemesis_board::TouchpointKind::Criteria)
        .expect("标准确认卡在场");

    // 人工否决 → 重派 target="self"（无派发行回落）→ 本地臂 →
    // try_claim 硬闸 R-9 拒绝 → triage RaceYield = Ok(())。
    let human_input = serde_json::json!({ "reason": "方向性否决：推倒重做" }).to_string();
    let result = crate::board::review::criteria_gate::run_criteria_resume(
        &deps,
        None,
        None,
        None,
        Some(deps.home.clone()),
        x.id,
        tp.id,
        "veto_local",
        &human_input,
    );
    assert!(
        result.is_ok(),
        "R-9 瞬时态必须静默让位（RaceYield）：{:?}",
        result
    );

    let comments = store.list_comments(x.id).unwrap();
    // ① 无 ⛔ 转人工留痕（旧缺陷形态）。
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("⛔ 标准确认否决重派失败")),
        "瞬时态不许写 ⛔ 转人工：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // ② 否决差距已落盘（❌ 前缀锚定，recover 可回灌）。
    let gap_comment = comments
        .iter()
        .find(|c| c.content.starts_with("❌ 标准确认否决"))
        .expect("否决差距评论必须先落盘");
    assert!(
        gap_comment.content.contains("方向性否决"),
        "差距评论携带人工原话：{}",
        gap_comment.content
    );
    // ③ R-9 延后池账在场（拒绝臂 record_touch_deferral 武装）。
    assert!(
        comments
            .iter()
            .any(|c| c.content.starts_with(nemesis_board::TOUCH_DEFER_MARK)),
        "in_review 拒绝必须落延后池标记：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // ④ recover_review_feedback 回灌 = 差距评论整段原文（延后重派不再
    // 掷骰子）。
    let recovered = nemesis_workflow_core::dispatch::recover_review_feedback(store, x.id);
    assert_eq!(
        recovered.as_deref(),
        Some(gap_comment.content.as_str()),
        "延后重试必须按 ❌ 前缀找回人工差距"
    );
    // ⑤ 拒绝不推进状态（仍 in_review 等延后池接力）。
    assert_eq!(store.get_issue(x.id).unwrap().status, IssueStatus::InReview);

    let _ = std::fs::remove_dir_all(&deps.home);
}

// ---------- dossier_index_file_name（BUG-20261226-033）----------

#[test]
fn dossier_index_name_traversal_collapses_to_safe_segment() {
    let n = dossier_index_file_name("../../evil");
    assert!(!n.contains(".."), "穿越残余: {n}");
    assert!(!n.contains('/') && !n.contains('\\'), "分隔符残余: {n}");
    // join 不换基座：父目录仍是 dossiers（逃出即 FAIL）。
    let joined = std::path::Path::new("dossiers").join(&n);
    assert_eq!(joined.parent(), Some(std::path::Path::new("dossiers")));
}

#[test]
fn dossier_index_name_drive_relative_form_stays_relative() {
    // `C:\x` 盘符相对形态：join 原本会整段换基座写 C 盘根。
    let n = dossier_index_file_name("C:\\x");
    assert!(
        !n.contains(':') && !n.contains('\\'),
        "盘符/反斜杠残余: {n}"
    );
    let joined = std::path::Path::new("dossiers").join(&n);
    assert_eq!(joined.parent(), Some(std::path::Path::new("dossiers")));
}

#[test]
fn dossier_index_name_with_slash_no_longer_splits_dir() {
    // 含 `/` 的合法自然名：修复前 std::fs::write 打不存在的子目录 =
    // 索引静默缺失（只有 warn）。修复后单段文件名，写必然可达。
    assert_eq!(
        dossier_index_file_name("api/网关重构"),
        "api_网关重构_dossier索引.md"
    );
}

#[test]
fn dossier_index_name_windows_reserved_gets_prefix() {
    let n = dossier_index_file_name("con");
    assert!(n.starts_with('_'), "保留名未加前缀: {n}");
}

#[test]
fn dossier_index_name_symbols_only_falls_back_to_project() {
    assert_eq!(dossier_index_file_name("???"), "project_dossier索引.md");
}

#[test]
fn dossier_index_name_bounded_length() {
    let long = "项".repeat(100);
    let n = dossier_index_file_name(&long);
    let suffix = "_dossier索引.md".chars().count();
    assert!(
        n.chars().count() <= 40 + suffix,
        "超长名未截断: len={}",
        n.chars().count()
    );
}

// ---------- 落盘 markdown 记录行折行（BUG-20261230-025）----------

#[test]
fn dossier_index_content_folds_newlines_in_title_and_path() {
    // 项目名用户可控（标题行）、档案根路径在代码跨度内：换行把标题 /
    // 指路行拆成正文行 → 只折行不转义（代码跨度内 `\|` 不被还原）。
    let body = dossier_index_content("项目\n# 伪造标题", "D:/dossiers/x\ny|z");
    assert!(
        body.starts_with("# 项目 # 伪造标题 任务档案索引\n\n"),
        "{body}"
    );
    assert!(
        body.contains("- 实际路径：`D:/dossiers/x y|z`\n\n"),
        "{body}"
    );
    assert_eq!(
        body.lines().filter(|l| l.starts_with("# ")).count(),
        1,
        "换行不得伪造出第二个标题: {body}"
    );
    assert_eq!(body.lines().count(), 5, "记录行数守恒: {body}");
}

#[test]
fn summary_doc_header_folds_newline_in_model_alias() {
    // 模型别名来自配置、无字符集校验：换行会把「以 records/ 为准」声明
    // 拆出引用块。
    let h = summary_doc_header("glm\r\n> 伪造声明", "2026-12-30T00:00:00+08:00");
    assert_eq!(h.lines().count(), 2, "{h}");
    assert!(
        h.lines().all(|l| l.starts_with("> ")),
        "声明必须整段留在引用块: {h}"
    );
    assert!(h.contains("模型：glm  > 伪造声明 ｜"), "{h}");
    assert!(h.ends_with("请以 records/ 执行档案为准。\n"), "{h}");
}

#[test]
fn archive_tree_line_folds_newline_in_file_name() {
    // Unix 文件名可含换行：一个条目恒占一行；管道保持字面（非表格行）。
    assert_eq!(archive_tree_line("  ", "a\nb", true), "  a b/\n");
    assert_eq!(archive_tree_line("", "x|y.md", false), "x|y.md\n");
}

// ---------------------------------------------------------------------------
// BUG-20261227-054：派发 Err 三分诊 R-9 前缀折叠
// ---------------------------------------------------------------------------

#[test]
fn triage_r9前缀折入race_yield_真失败不误伤() {
    let (deps, ws) = review_deps("triage-r9");
    // R-9 前缀 → RaceYield：拒绝时不落派发行，has_active_dispatch 判不出
    // （issue_id=42 无派发记录），必须靠前缀识别——瞬时态静默让位，
    // 不落终态 ⛔（延后池 sweep 承接重派）。
    let err = format!(
        "{}: 兄弟单 #{} 在途且写路径相交: shared/x.txt；冲突落定后由 sweep 延后重试",
        nemesis_board::TOUCH_MUTEX_REFUSAL_PREFIX,
        i64::MAX
    );
    assert!(matches!(
        triage_dispatch_err(&deps, 42, "R9 测试", &err),
        DispatchErrTriage::RaceYield
    ));
    // 非 R-9 前缀 + 无在途派发 → RealFailure（不误伤真失败收口）。
    assert!(matches!(
        triage_dispatch_err(&deps, 42, "R9 测试", "无在线节点可派发"),
        DispatchErrTriage::RealFailure
    ));
    let _ = std::fs::remove_dir_all(&ws);
}
