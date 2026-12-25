//! plan 链确定性伴生件单测（B2.3 ④-a 下沉伴生）：`consume_plan_preview`
//! 三态语义（一次性消费 / 不匹配放回 / 过期走不匹配臂——旧行为逐位钉死）
//! + 配置现读两件的缺省方向（None home = 缺省值，零 IO）。
//!
//! PLAN_CACHE 是进程级全局：本文件用例全部用独占前缀键（`cpp-`）互不相撞，
//! 结尾清理；同一键内多断言串行完成。

use super::*;

fn mk_preview(issue_id: i64, created_at: std::time::Instant) -> PlanPreview {
    PlanPreview {
        issue_id,
        subs: vec![nemesis_board::PlannedSubIssue {
            title: "子单一".to_string(),
            ..nemesis_board::PlannedSubIssue::default()
        }],
        downgrades: Vec::new(),
        scope_expansions: Vec::new(),
        created_at,
    }
}

/// 清指定键（测试收尾；防并行形态下泄漏干扰同键后续批次）。
fn drop_key(plan_id: &str) {
    PLAN_CACHE.lock().remove(plan_id);
}

#[test]
fn consume_plan_preview_takes_matching_fresh_preview_exactly_once() {
    let key = "cpp-once-1";
    drop_key(key);
    PLAN_CACHE
        .lock()
        .insert(key.to_string(), mk_preview(4201, std::time::Instant::now()));

    let p = consume_plan_preview(key, 4201).expect("匹配且未过期必须取出成功");
    assert_eq!(p.issue_id, 4201);
    assert_eq!(p.subs.len(), 1);

    // 一次性消费：第二次同键 = 已被移除。
    let err = consume_plan_preview(key, 4201).unwrap_err();
    assert!(
        err.contains("plan_id 不存在或已被消费"),
        "一次性消费语义：{err}"
    );
}

#[test]
fn consume_plan_preview_reinserts_mismatched_issue_and_keeps_it_available() {
    let key = "cpp-mismatch-1";
    drop_key(key);
    PLAN_CACHE
        .lock()
        .insert(key.to_string(), mk_preview(4202, std::time::Instant::now()));

    // 贴错 issue：拒绝且**放回**（不误伤在途预览）。
    let err = consume_plan_preview(key, 9999).unwrap_err();
    assert!(err.contains("plan 与该 issue 不匹配"), "{err}");
    assert!(
        PLAN_CACHE.lock().contains_key(key),
        "不匹配分支必须放回缓存"
    );

    // 放回后原 issue 仍可正常消费（放回不是污染）。
    let p = consume_plan_preview(key, 4202).expect("放回后原 issue 消费应成功");
    assert_eq!(p.issue_id, 4202);
    drop_key(key);
}

#[test]
fn consume_plan_preview_expired_entry_goes_through_mismatch_branch() {
    // 旧行为逐位钉死：guard 把 issue 匹配与 TTL 合并在一个分支——过期
    // 条目（即使 issue 匹配）落入「不匹配」臂：放回 + 同一文案（由各读
    // 投影的 TTL 惰性过滤最终清走）。
    let key = "cpp-expired-1";
    drop_key(key);
    let stale = std::time::Instant::now()
        .checked_sub(PLAN_TTL)
        .and_then(|t| t.checked_sub(std::time::Duration::from_secs(1)))
        .expect("Instant 减法在本平台必然可行");
    PLAN_CACHE
        .lock()
        .insert(key.to_string(), mk_preview(4203, stale));

    let err = consume_plan_preview(key, 4203).unwrap_err();
    assert!(
        err.contains("plan 与该 issue 不匹配，请重新拆解"),
        "过期条目走不匹配臂（旧行为）：{err}"
    );
    assert!(PLAN_CACHE.lock().contains_key(key), "过期分支同样放回");
    drop_key(key);
}

#[test]
fn config_readers_default_direction_on_missing_home() {
    // None home = 全缺省（零 IO 的确定性臂）。
    let cfg = plan_chain_cfg(None);
    assert_eq!(cfg, nemesis_config::BoardPlanConfig::default());
    assert_eq!(board_discussion_wait_secs(None), 1800);
}

// ---------------------------------------------------------------------------
// BUG-20261211-012：confirm_plan_core 落库/依赖边中断臂父单留痕 + 尾部视图
// 降级回归锁。故障面 = 对 board.db 开第二连接装 SQLite 触发器 RAISE(ABORT) /
// DROP TABLE（与 dispatch/claim_abort_tests 同形态），复刻「部分批次已落库
// 后中断」与「全部落定后视图组装炸」两个窗口。无后端/空候选 → step3 派发
// 恒 Err（⛔ 评论臂），对本案三条新臂零干扰。
// ---------------------------------------------------------------------------

fn fault_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-plantest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// 开 store + 建父单，返回（store, 父单, db 路径）（二连接故障注入需要 db）。
fn open_fault_store(
    name: &str,
) -> (
    std::sync::Arc<nemesis_board::store::BoardStore>,
    nemesis_board::Issue,
    std::path::PathBuf,
) {
    let db = fault_dir(name).join("board.db");
    let store =
        std::sync::Arc::new(nemesis_board::store::BoardStore::open(&db, "NB").expect("open store"));
    let parent = store
        .create_issue(nemesis_board::NewIssue {
            title: "拆解父单".into(),
            ..nemesis_board::NewIssue::default()
        })
        .expect("create parent");
    (store, parent, db)
}

fn fault_sub(title: &str) -> nemesis_board::PlannedSubIssue {
    nemesis_board::PlannedSubIssue {
        title: title.to_string(),
        ..nemesis_board::PlannedSubIssue::default()
    }
}

/// 无候选/无后端/无专家的 confirm 驱动（step3 派发恒 Err，被既有 ⛔ 臂收口）。
fn run_confirm(
    store: &std::sync::Arc<nemesis_board::store::BoardStore>,
    parent: &nemesis_board::Issue,
    subs: Vec<nemesis_board::PlannedSubIssue>,
) -> Result<serde_json::Value, String> {
    super::confirm_plan_core(
        None,
        store,
        &[],
        &|_: &str| -> Option<std::sync::Arc<dyn crate::backend::ExecutionBackend>> { None },
        &[],
        parent,
        subs,
        &nemesis_board::Actor::system("plan-fault-test"),
        &[],
        &|_: &std::sync::Arc<nemesis_board::store::BoardStore>,
          _: i64,
          _: &nemesis_board::Actor| {},
    )
}

fn parent_system_comments(
    store: &std::sync::Arc<nemesis_board::store::BoardStore>,
    parent_id: i64,
) -> Vec<String> {
    store
        .list_comments(parent_id)
        .expect("list comments")
        .into_iter()
        .filter(|c| c.ctype == nemesis_board::CommentType::System)
        .map(|c| c.content)
        .collect()
}

#[test]
fn confirm_plan_create_failure_leaves_parent_trace_and_errors() {
    let (store, parent, db) = open_fault_store("create-fault");
    // 触发器打 `issue` 表 INSERT：step1 首张子单 create_issue 即炸（父单
    // 在装触发器前已建，不受影响）——复刻「整批确认首张就中断」窗口。
    let conn = rusqlite::Connection::open(&db).expect("二连接打开 board.db");
    conn.execute_batch(
        "CREATE TRIGGER create_fault BEFORE INSERT ON issue
         BEGIN SELECT RAISE(ABORT, 'fault-injection'); END;",
    )
    .expect("建 create 故障触发器");

    let err = run_confirm(&store, &parent, vec![fault_sub("甲"), fault_sub("乙")]).unwrap_err();
    assert!(
        err.contains("拆解落库中断"),
        "中断臂必须上抛带现场语义的 Err：{err}"
    );
    let comments = parent_system_comments(&store, parent.id);
    assert!(
        comments
            .iter()
            .any(|c| c.starts_with("⛔ 拆解落库中断") && c.contains("已建 0/2")),
        "父单必须留系统评论（已建 0/2 现场）：{comments:?}"
    );
    assert!(
        store
            .list_children(parent.id)
            .expect("list children")
            .is_empty(),
        "首张即中断：零张子单建成"
    );
    let _ = std::fs::remove_dir_all(db.parent().expect("db parent"));
}

#[test]
fn confirm_plan_dependency_failure_leaves_parent_trace_and_errors() {
    let (store, parent, db) = open_fault_store("dep-fault");
    // 触发器打 `issue_dependency` 的 INSERT：step1 整批成功；step2 空依赖边
    // 只有 DELETE 不触发，首个非空依赖边（第 2 张）炸——复刻「整批子单已
    // 落库但依赖边挂载中断」窗口（断点前已挂、其后缺依赖边）。
    let conn = rusqlite::Connection::open(&db).expect("二连接打开 board.db");
    conn.execute_batch(
        "CREATE TRIGGER dep_fault BEFORE INSERT ON issue_dependency
         BEGIN SELECT RAISE(ABORT, 'fault-injection'); END;",
    )
    .expect("建依赖边故障触发器");

    let mut sub_b = fault_sub("乙");
    sub_b.depends_on = vec![0];
    let subs = vec![fault_sub("甲"), sub_b];
    let err = run_confirm(&store, &parent, subs).unwrap_err();
    assert!(
        err.contains("依赖边挂载中断"),
        "中断臂必须上抛带现场语义的 Err：{err}"
    );
    let comments = parent_system_comments(&store, parent.id);
    let dep_comment = comments
        .iter()
        .find(|c| c.starts_with("⛔ 依赖边挂载中断"))
        .expect("父单必须留依赖边中断系统评论");
    assert!(
        dep_comment.contains("第 2/2 张"),
        "评论必须带断点现场（第 2/2 张）：{dep_comment}"
    );
    // step1 已落库的子单不得回滚（不回滚整批纪律）。
    let children = store.list_children(parent.id).expect("list children");
    assert_eq!(children.len(), 2, "step1 建成的子单必须保留: {children:?}");
    // 断点单依赖边保持未挂（事务回滚 DELETE+INSERT）。
    assert!(
        store
            .dependencies_of(children[1].id)
            .expect("dependencies_of")
            .is_empty(),
        "断点子单依赖边必须未挂（残缺批次现场保留）"
    );
    let _ = std::fs::remove_dir_all(db.parent().expect("db parent"));
}

/// BUG-20261225-024：确认/落库前按现态回读父单——终态父单（cancelled/
/// done）拒发，零子单落库（预览从生成到确认隔着人工窗口，父单可能已
/// 落定；dispatch 父单存活闸只拦 Cancelled 的派发，拦不住落库）。非终态
///（blocked）照常确认（对照臂；空候选 = 派发波自然停车，既有语义）。
#[test]
fn confirm_plan_refuses_terminal_parent_by_live_read() {
    // cancelled 臂
    let (store, parent, db) = open_fault_store("confirm-cancelled-parent");
    store
        .transition_issue(
            parent.id,
            nemesis_board::IssueStatus::Cancelled,
            &nemesis_board::Actor::system("t"),
        )
        .expect("cancel parent");
    let err = run_confirm(&store, &parent, vec![fault_sub("甲")]).unwrap_err();
    assert!(err.contains("终态"), "诚实拒发: {err}");
    assert!(
        store
            .list_children(parent.id)
            .expect("list children")
            .is_empty(),
        "终态父单零子单"
    );
    let _ = std::fs::remove_dir_all(db.parent().expect("db parent"));

    // done 臂
    let (store, parent, db) = open_fault_store("confirm-done-parent");
    store
        .transition_issue(
            parent.id,
            nemesis_board::IssueStatus::Done,
            &nemesis_board::Actor::system("t"),
        )
        .expect("done parent");
    let err = run_confirm(&store, &parent, vec![fault_sub("甲")]).unwrap_err();
    assert!(err.contains("终态"), "done 父单同样拒发: {err}");
    assert!(
        store
            .list_children(parent.id)
            .expect("list children")
            .is_empty(),
        "done 父单零子单"
    );
    let _ = std::fs::remove_dir_all(db.parent().expect("db parent"));

    // 对照臂：blocked（非终态）照常确认落库
    let (store, parent, db) = open_fault_store("confirm-blocked-parent-ok");
    store
        .transition_issue(
            parent.id,
            nemesis_board::IssueStatus::Blocked,
            &nemesis_board::Actor::system("t"),
        )
        .expect("block parent");
    let out = run_confirm(&store, &parent, vec![fault_sub("甲")]).expect("非终态父单照常确认");
    assert_eq!(
        out["created"].as_array().expect("created 数组").len(),
        1,
        "非终态父单照常落库: {out}"
    );
    let _ = std::fs::remove_dir_all(db.parent().expect("db parent"));
}

#[test]
fn confirm_plan_tail_view_failure_degrades_instead_of_reversing() {
    let (store, parent, db) = open_fault_store("tail-view-fault");
    // DROP `comment` 表：step1/step2 照常（零评论写入）；step3 派发恒 Err
    // 且 ⛔ 评论臂 best-effort 容忍；全部落定后尾部 issue_to_view 的
    // list_comments 炸——旧行为 `?` 上抛把整批确认反转成失败（预览已消费
    // 不可重试）。修复后降级最小视图（view_degraded=true）。
    let conn = rusqlite::Connection::open(&db).expect("二连接打开 board.db");
    conn.execute_batch("DROP TABLE comment;")
        .expect("drop comment 表");

    let out = run_confirm(&store, &parent, vec![fault_sub("甲"), fault_sub("乙")])
        .expect("全部落定后视图组装失败不得反转调用结果");
    assert_eq!(
        out["created"].as_array().expect("created 数组").len(),
        2,
        "两子单都已落库: {out}"
    );
    assert_eq!(
        out["issue"]["view_degraded"],
        serde_json::json!(true),
        "视图降级标记必须在场: {out}"
    );
    let _ = std::fs::remove_dir_all(db.parent().expect("db parent"));
}
