//! 本地档专家自动阶梯接线回归锁（专家自动阶梯计划 批2 验收 2/3）：
//! 开关两臂（缺省 true 生效 / false 回旧形态恒 self）+ 全灭 📐 留痕 +
//! 命中 🎯 留痕（含名册比对明细）+ 空名册静默 + 显式指派优先不跑阶梯。
//!
//! 进程级纪律（tier_tests 同款）：注册表操作全程持
//! [`BACKEND_REGISTRY_TEST_LOCK`]、测试尾清空；每测独立临时库。

use std::sync::Arc;

use nemesis_board::models::{IssueStatus, NewIssue};
use nemesis_board::store::BoardStore;
use nemesis_config::BoardFlagConfig;

use super::dispatch_subissue_auto_core;
use crate::backend::{
    BACKEND_REGISTRY_TEST_LOCK, BackendAdmission, BackendCandidate, DispatchRequest,
    ExecutionBackend, clear_execution_backends, register_execution_backend,
};
use crate::expert_match::LocalExpertCandidate;

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-expertest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("expert-test")
}

fn new_issue(
    store: &Arc<BoardStore>,
    title: &str,
    profession: Option<&str>,
    tags: &[&str],
) -> nemesis_board::models::Issue {
    store
        .create_issue(NewIssue {
            title: title.into(),
            required_profession: profession.map(|p| p.to_string()),
            required_tags: tags.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        })
        .expect("create issue")
}

/// 阶梯评论计数（🎯 命中 + 📐 全灭）——派发链路本身会写派发/送达类系统
/// 评论，「零评论」断言过强；阶梯语义只认自己落的两种标记。
fn ladder_comment_count(store: &Arc<BoardStore>, id: i64) -> usize {
    store
        .list_comments(id)
        .expect("comments")
        .iter()
        .filter(|c| c.content.contains("🎯 专家定向") || c.content.contains("📐 专家阶梯"))
        .count()
}

fn roster_designer() -> Vec<LocalExpertCandidate> {
    vec![LocalExpertCandidate {
        slug: "design-ui-designer".to_string(),
        tags: vec!["figma".to_string(), "interface".to_string()],
        model: String::new(),
    }]
}

/// 本地假执行体（tier_tests 同款——本文件只验证目标解析路由语义）。
struct LocalFakeBackend {
    counter: std::sync::atomic::AtomicUsize,
}

impl LocalFakeBackend {
    fn new() -> Self {
        Self {
            counter: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl ExecutionBackend for LocalFakeBackend {
    fn id(&self) -> &str {
        "local"
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        vec![]
    }

    fn can_run(&self, _req: &DispatchRequest) -> Result<bool, String> {
        Ok(true)
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        None
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        true
    }

    fn begin(&self, _req: &DispatchRequest) -> Result<String, String> {
        let n = self
            .counter
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        Ok(format!("local-e{n}"))
    }

    fn submit(&self, _task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        Ok(BackendAdmission {
            canonical_worker: req.target,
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

fn backend_of(node: &str) -> Option<Arc<dyn ExecutionBackend>> {
    crate::backend::execution_backend_by_id(node)
}

#[test]
fn 阶梯开_命中专家_发车带_target_留痕() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalFakeBackend::new()));

    let store = open_store("expert-hit");
    let issue = new_issue(&store, "阶梯命中专家", Some("ui-design"), &["ui"]);
    let cfg = BoardFlagConfig::default();
    assert!(cfg.expert_auto, "缺省 = true（新默认）");

    let out = dispatch_subissue_auto_core(
        Some(&cfg),
        &store,
        &[],
        &backend_of,
        &roster_designer(),
        issue.id,
        &actor(),
        false,
    )
    .expect("阶梯派发应成功");
    assert_eq!(out.expect("应有派发结果")["dispatched"], true, "应派出");

    let after = store.get_issue(issue.id).expect("get");
    assert_eq!(
        after.assignee_id.as_deref(),
        Some("expert:design-ui-designer"),
        "命中专家 = expert:<slug> 接收者"
    );
    assert_eq!(after.status, IssueStatus::InProgress);

    // 🎯 留痕评论：阶梯级 + 命中目标 + 名册比对 + model 覆盖。
    let comments = store.list_comments(issue.id).expect("comments");
    let hit = comments
        .iter()
        .find(|c| c.content.contains("🎯 专家定向"))
        .expect("应有 🎯 留痕评论");
    assert!(
        hit.content.contains("阶梯 L1"),
        "双匹配应 L1：{}",
        hit.content
    );
    assert!(hit.content.contains("expert:design-ui-designer"));
    assert!(hit.content.contains("名册比对（1 人）"));
    assert!(hit.content.contains("model 覆盖：主模型（无覆盖）"));

    clear_execution_backends();
}

#[test]
fn 阶梯关_回旧形态恒self_零评论() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalFakeBackend::new()));

    let store = open_store("expert-off");
    let issue = new_issue(&store, "开关关回旧形态", Some("ui-design"), &["ui"]);
    let mut cfg = BoardFlagConfig::default();
    cfg.expert_auto = false;

    let out = dispatch_subissue_auto_core(
        Some(&cfg),
        &store,
        &[],
        &backend_of,
        &roster_designer(),
        issue.id,
        &actor(),
        false,
    )
    .expect("旧行为派发应成功");
    assert_eq!(out.expect("应有派发结果")["dispatched"], true, "应派出");

    let after = store.get_issue(issue.id).expect("get");
    assert_eq!(
        after.assignee_id.as_deref(),
        Some("self"),
        "开关关 = 自动派发恒 self（专家仅显式定向）"
    );
    assert_eq!(
        ladder_comment_count(&store, issue.id),
        0,
        "旧形态无阶梯留痕评论"
    );

    clear_execution_backends();
}

#[test]
fn 阶梯开_全灭_落self带_miss_留痕与建议() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalFakeBackend::new()));

    let store = open_store("expert-miss");
    let issue = new_issue(&store, "阶梯全灭落兜底", Some("data-pipeline"), &["spark"]);
    let cfg = BoardFlagConfig::default();

    let out = dispatch_subissue_auto_core(
        Some(&cfg),
        &store,
        &[],
        &backend_of,
        &roster_designer(),
        issue.id,
        &actor(),
        false,
    )
    .expect("全灭兜底派发应成功");
    assert_eq!(out.expect("应有派发结果")["dispatched"], true, "应派出");

    let after = store.get_issue(issue.id).expect("get");
    assert_eq!(
        after.assignee_id.as_deref(),
        Some("self"),
        "全灭落 self 通用子代理兜底"
    );

    // 📐 留痕：required 原文 + 名册明细 + tags 补写建议。
    let comments = store.list_comments(issue.id).expect("comments");
    let miss = comments
        .iter()
        .find(|c| c.content.contains("📐 专家阶梯全未命中"))
        .expect("应有 📐 留痕评论");
    assert!(miss.content.contains("required_profession=data-pipeline"));
    assert!(miss.content.contains("名册比对明细"));
    assert!(miss.content.contains("EXPERT.md tags 补"));

    clear_execution_backends();
}

#[test]
fn 阶梯开_空名册_静默self无评论() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalFakeBackend::new()));

    let store = open_store("expert-empty");
    let issue = new_issue(&store, "空名册直跳", Some("ui-design"), &["ui"]);
    let cfg = BoardFlagConfig::default();

    let out = dispatch_subissue_auto_core(
        Some(&cfg),
        &store,
        &[],
        &backend_of,
        &[], // 空名册（含模式关投影为空）= 直跳 self
        issue.id,
        &actor(),
        false,
    )
    .expect("空名册派发应成功");
    assert_eq!(out.expect("应有派发结果")["dispatched"], true, "应派出");

    assert_eq!(
        store
            .get_issue(issue.id)
            .expect("get")
            .assignee_id
            .as_deref(),
        Some("self"),
        "空名册 = self 旧行为"
    );
    assert_eq!(
        ladder_comment_count(&store, issue.id),
        0,
        "空名册无可比对信息 = 静默（不落 📐）"
    );

    clear_execution_backends();
}

#[test]
fn 显式指派优先_不跑阶梯不落评论() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalFakeBackend::new()));

    let store = open_store("expert-explicit");
    let issue = new_issue(&store, "显式定向优先", Some("ui-design"), &["ui"]);
    store
        .assign_issue(
            issue.id,
            Some(nemesis_board::assignment::AssignmentType::Worker),
            Some("expert:design-ui-designer".to_string()),
            &actor(),
        )
        .expect("显式指派");
    let cfg = BoardFlagConfig::default();

    let out = dispatch_subissue_auto_core(
        Some(&cfg),
        &store,
        &[],
        &backend_of,
        &roster_designer(),
        issue.id,
        &actor(),
        false,
    )
    .expect("显式指派派发应成功");
    assert_eq!(out.expect("应有派发结果")["dispatched"], true, "应派出");

    assert_eq!(
        store
            .get_issue(issue.id)
            .expect("get")
            .assignee_id
            .as_deref(),
        Some("expert:design-ui-designer"),
        "显式指派原样延续"
    );
    // 显式定向 = 用户意志，无阶梯评论（评论只记自动解析过程）。
    assert_eq!(
        ladder_comment_count(&store, issue.id),
        0,
        "显式指派不落阶梯评论"
    );

    clear_execution_backends();
}

/// BUG-20261217-031 回归锁：停车单 sweep 重试（每 tick 重走 target 解析）
/// 不重打同形阶梯评论——🎯/📐 与 ⏸/⚠ 同纪律有去重。复现链：local
/// backend begin 失败（执行器临时不可用形态）→ auto_core Err（装配侧
/// 停车，评论已打、assignee 未写）→ sweep 重跑 auto_core。形别变化
/// （名册变化 📐↔🎯）照打新评论（有信息量）。
#[test]
fn sweep重试_同形阶梯评论不重打_形别变化照打() {
    struct FailingBegin;
    impl ExecutionBackend for FailingBegin {
        fn id(&self) -> &str {
            "local"
        }
        fn declares(&self) -> Vec<BackendCandidate> {
            vec![]
        }
        fn can_run(&self, _req: &DispatchRequest) -> Result<bool, String> {
            Ok(true)
        }
        fn max_inflight(&self, _node_id: &str) -> Option<u32> {
            None
        }
        fn supports_file_anchor(&self, _node_id: &str) -> bool {
            true
        }
        fn begin(&self, _req: &DispatchRequest) -> Result<String, String> {
            Err("执行器临时不可用（停车重试形态）".to_string())
        }
        fn submit(
            &self,
            _task_id: &str,
            _req: DispatchRequest,
        ) -> Result<BackendAdmission, String> {
            unreachable!("begin 已 Err，submit 不达")
        }
        fn cancel(&self, _task_id: &str, _reason: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn status(&self) -> Result<(), String> {
            Ok(())
        }
    }

    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(FailingBegin));

    let store = open_store("expert-dedup");
    let issue = new_issue(&store, "停车重试去重单", Some("ui-design"), &["ui"]);
    let cfg = BoardFlagConfig::default();

    // 首派：🎯 打出，begin Err = 停车。
    assert!(
        dispatch_subissue_auto_core(
            Some(&cfg),
            &store,
            &[],
            &backend_of,
            &roster_designer(),
            issue.id,
            &actor(),
            false,
        )
        .is_err(),
        "begin 失败 = 派发 Err（装配侧停车）"
    );
    assert_eq!(ladder_comment_count(&store, issue.id), 1, "首派一条 🎯");

    // sweep 重试 ×2（每 tick 重走 target 解析）：同形 🎯 不重打。
    for _ in 0..2 {
        assert!(
            dispatch_subissue_auto_core(
                Some(&cfg),
                &store,
                &[],
                &backend_of,
                &roster_designer(),
                issue.id,
                &actor(),
                false,
            )
            .is_err()
        );
    }
    assert_eq!(
        ladder_comment_count(&store, issue.id),
        1,
        "sweep 重试同形 🎯 不重打（缺陷本体 = 旧代码这里变 3）"
    );

    // 形别变化：名册换无匹配名单 → 📐 照打（形别不同 = 有信息量）。
    let miss_roster = vec![LocalExpertCandidate {
        slug: "data-pipeline-eng".to_string(),
        tags: vec!["spark".to_string()],
        model: String::new(),
    }];
    assert!(
        dispatch_subissue_auto_core(
            Some(&cfg),
            &store,
            &[],
            &backend_of,
            &miss_roster,
            issue.id,
            &actor(),
            false,
        )
        .is_err()
    );
    assert_eq!(
        ladder_comment_count(&store, issue.id),
        2,
        "形别变化 📐 照打（1 🎯 + 1 📐）"
    );

    // 修复执行器后成功派发：不追加同形 🎯（同名册同结论）。
    register_execution_backend(Arc::new(LocalFakeBackend::new()));
    let out = dispatch_subissue_auto_core(
        Some(&cfg),
        &store,
        &[],
        &backend_of,
        &roster_designer(),
        issue.id,
        &actor(),
        false,
    )
    .expect("修复后派发应成功");
    assert_eq!(out.expect("应有派发结果")["dispatched"], true, "应派出");
    assert_eq!(
        ladder_comment_count(&store, issue.id),
        2,
        "成功派发不追加同形 🎯（仍 1 🎯 + 1 📐）"
    );

    clear_execution_backends();
}
