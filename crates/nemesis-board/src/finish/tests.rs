//! [`crate::finish`] 谓词矩阵测试：五条件各臂 + 去重行为，全部纯 store
//! 夹具（无 LLM、无网络）。

use super::*;
use crate::models::{CommentType, NewComment, NewIssue};

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_store(name: &str) -> (BoardStore, PathBuf) {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-finishtest-{}-{name}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    (store, dir)
}

fn make_child(store: &BoardStore, title: &str) -> Issue {
    let creator = Actor::agent("node-a");
    store
        .create_issue(NewIssue {
            title: title.to_string(),
            creator: creator.clone(),
            ..NewIssue::default()
        })
        .unwrap()
}

fn set_status(store: &BoardStore, id: i64, status: IssueStatus) {
    let actor = Actor::agent("node-a");
    // 状态机直达：backlog → in_progress → 目标（done/in_review/cancelled
    // 均从 in_progress 合法可达）。
    if status != IssueStatus::Backlog {
        store
            .transition_issue(id, IssueStatus::InProgress, &actor)
            .unwrap();
    }
    if status != IssueStatus::InProgress {
        store.transition_issue(id, status, &actor).unwrap();
    }
}

/// transition 后重取（本地 Issue 是创建时的快照，状态会过期）。
fn refresh(store: &BoardStore, issues: &[i64]) -> Vec<Issue> {
    issues
        .iter()
        .map(|id| store.get_issue(*id).unwrap())
        .collect()
}

fn add_comment(store: &BoardStore, issue_id: i64, author: Actor, content: &str) {
    store
        .add_comment(NewComment {
            issue_id,
            author,
            content: content.to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();
}

fn unknown_body(items: &[&str]) -> String {
    let mut body = String::from("❓ 评审存疑事项（unknown 清单，自动收口检查会核对裁决状态）：");
    for u in items {
        body.push_str(&format!("\nunknown: {u}"));
    }
    body
}

fn cleanup(dir: &PathBuf) {
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn clean_subtree_passes() {
    let (store, dir) = temp_store("clean-pass");
    let a = make_child(&store, "子单甲");
    let b = make_child(&store, "子单乙");
    set_status(&store, a.id, IssueStatus::Done);
    set_status(&store, b.id, IssueStatus::Done);
    let subtree = refresh(&store, &[a.id, b.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(gaps.is_empty(), "全 done 干净子树必须放行: {gaps:?}");
    cleanup(&dir);
}

#[test]
fn mid_flight_child_blocks_cond1() {
    let (store, dir) = temp_store("cond1-midflight");
    let done = make_child(&store, "已完成");
    let flying = make_child(&store, "执行中");
    set_status(&store, done.id, IssueStatus::Done);
    set_status(&store, flying.id, IssueStatus::InProgress);
    let subtree = refresh(&store, &[done.id, flying.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(
        gaps.iter().any(|g| g.contains("① 子树存在未终态单据")),
        "非终态子单必须触发 ①: {gaps:?}"
    );
    cleanup(&dir);
}

#[test]
fn fail_class_marker_distinguishes_cond2() {
    let (store, dir) = temp_store("cond2-fail-class");
    let flying = make_child(&store, "失败待重派");
    set_status(&store, flying.id, IssueStatus::InProgress);
    // 无标记：① + ② 都触发。
    let subtree = refresh(&store, &[flying.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(gaps.iter().any(|g| g.contains("① ")), "{gaps:?}");
    assert!(
        gaps.iter().any(|g| g.contains("② 子树存在未收尾失败单")),
        "无 fail_class 标记的非 done 单必须触发 ②: {gaps:?}"
    );
    // 落 fail_class 标记行（gateway 写回失败评论形态）：② 满足，① 仍触发。
    add_comment(
        &store,
        flying.id,
        Actor::agent("node-b"),
        "⛔ worker 汇报失败：\n\n环境缺依赖\n\nfail_class: environmental",
    );
    let gaps = evaluate_parent_finish(&store, &[flying]);
    assert!(gaps.iter().any(|g| g.contains("① ")), "{gaps:?}");
    assert!(
        !gaps.iter().any(|g| g.contains("② 子树存在未收尾失败单")),
        "带 fail_class 标记的单不得再触发 ②: {gaps:?}"
    );
    cleanup(&dir);
}

/// 批4（4-3，评论去 IPC 化）：② 失败分类判定列优先——派发行 `fail_class`
/// 列在手即权威（无评论标记行同样算收尾）；空串是写回面「显式无分类 /
/// 成功写回」权威值，不算带分类；列全空（升级前旧单据）回落评论标记行
///（上一用例 `fail_class_marker_distinguishes_cond2` 钉住回落臂）。
#[test]
fn fail_class_column_authoritative_and_empty_string_is_not_a_class() {
    let (store, dir) = temp_store("cond2-column-first");
    // 列在手 + 无任何评论标记行 → 已收尾（② 不触发；① 仍触发）。
    let a = make_child(&store, "列在手无评论");
    set_status(&store, a.id, IssueStatus::InProgress);
    store
        .insert_dispatch("task-fc-col-1", a.id, "node-c", &Actor::agent("node-a"))
        .unwrap();
    store
        .finish_dispatch("task-fc-col-1", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .set_dispatch_outcome("task-fc-col-1", Some("environmental"), None, None)
        .unwrap();
    let subtree = refresh(&store, &[a.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(gaps.iter().any(|g| g.contains("① ")), "{gaps:?}");
    assert!(
        !gaps.iter().any(|g| g.contains("② ")),
        "列在手即权威，无评论标记行也算收尾: {gaps:?}"
    );

    // 空串（显式无分类）不算带分类 → ② 照常触发。
    let b = make_child(&store, "空串显式无分类");
    set_status(&store, b.id, IssueStatus::InProgress);
    store
        .insert_dispatch("task-fc-col-2", b.id, "node-c", &Actor::agent("node-a"))
        .unwrap();
    store
        .finish_dispatch("task-fc-col-2", crate::models::dispatch_state::FAILED)
        .unwrap();
    store
        .set_dispatch_outcome("task-fc-col-2", Some(""), None, None)
        .unwrap();
    let subtree = refresh(&store, &[b.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(
        gaps.iter().any(|g| g.contains("② ")),
        "空串 = 显式无分类，不得当带分类放行: {gaps:?}"
    );
    cleanup(&dir);
}

/// ⑤ cancelled 缺口闸：子树含 cancelled = 范围缺口需人工裁决（父单不
/// 自动收口、不自动取消——停车等人）。收口面对 done ∪ cancelled 子树产出
/// ⑤（不夹带 ①②——cancelled 仍是终态、视作已收尾）。
#[test]
fn cancelled_child_blocks_finish_with_cond5_gap() {
    let (store, dir) = temp_store("cond5-cancelled");
    let done = make_child(&store, "已完成");
    let gone = make_child(&store, "已取消");
    set_status(&store, done.id, IssueStatus::Done);
    set_status(&store, gone.id, IssueStatus::Cancelled);
    let subtree = refresh(&store, &[done.id, gone.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(
        gaps.iter().any(|g| g.contains("⑤ 子树存在 cancelled 缺口")),
        "done ∪ cancelled 子树必须触发 ⑤（范围缺口需人工裁决）: {gaps:?}"
    );
    assert!(
        !gaps.iter().any(|g| g.contains("① ") || g.contains("② ")),
        "cancelled 仍是终态：①② 不得触发: {gaps:?}"
    );
    cleanup(&dir);
}

#[test]
fn active_dispatch_blocks_cond3() {
    let (store, dir) = temp_store("cond3-inflight");
    let done = make_child(&store, "已完成但有新派发");
    set_status(&store, done.id, IssueStatus::Done);
    store
        .insert_dispatch("task-finish-1", done.id, "node-c", &Actor::agent("node-a"))
        .unwrap();
    let subtree = refresh(&store, &[done.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(
        gaps.iter().any(|g| g.contains("③ 子树存在活跃派发")),
        "queued 派发在途必须触发 ③: {gaps:?}"
    );
    assert!(gaps.iter().any(|g| g.contains("task-finish-1")), "{gaps:?}");
    // 终态化派发后放行。
    store
        .finish_dispatch("task-finish-1", crate::models::dispatch_state::DONE)
        .unwrap();
    let subtree = refresh(&store, &[done.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(
        !gaps.iter().any(|g| g.contains("③ ")),
        "派发终态后 ③ 必须放行: {gaps:?}"
    );
    cleanup(&dir);
}

#[test]
fn pending_unknown_blocks_cond4_and_admin_reply_adjudicates() {
    let (store, dir) = temp_store("cond4-unknown");
    let done = make_child(&store, "已完成存疑");
    set_status(&store, done.id, IssueStatus::Done);
    add_comment(
        &store,
        done.id,
        Actor::system("board-review"),
        &unknown_body(&["副作用落点不明", "耗时统计缺失"]),
    );
    let subtree = refresh(&store, &[done.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    let c4 = gaps
        .iter()
        .find(|g| g.contains("④ 存在未裁决 unknown 清单"))
        .expect("未裁决 unknown 必须触发 ④");
    assert!(c4.contains("副作用落点不明"), "{c4}");
    assert!(c4.contains("耗时统计缺失"), "{c4}");
    assert!(c4.contains(&done.number), "④ 必须标注所在单号: {c4}");

    // agent 评论不裁决。
    add_comment(&store, done.id, Actor::agent("node-b"), "我看过了，没问题");
    let subtree = refresh(&store, &[done.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(
        gaps.iter().any(|g| g.contains("④ ")),
        "agent 评论不得充当裁决: {gaps:?}"
    );
    // system 评论不裁决。
    add_comment(&store, done.id, Actor::system("board"), "系统备注");
    let subtree = refresh(&store, &[done.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(
        gaps.iter().any(|g| g.contains("④ ")),
        "system 评论不得充当裁决: {gaps:?}"
    );
    // admin 评论在标记之前不算（本轮先 admin 后标记）。
    let other = make_child(&store, "admin先行");
    set_status(&store, other.id, IssueStatus::Done);
    add_comment(&store, other.id, Actor::admin("boss"), "先记一笔");
    add_comment(
        &store,
        other.id,
        Actor::system("board-review"),
        &unknown_body(&["存疑事项乙"]),
    );
    let subtree = refresh(&store, &[other.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(
        gaps.iter().any(|g| g.contains("④ ")),
        "admin 评论在标记之前不得视为裁决: {gaps:?}"
    );
    // admin 评论在标记之后 = 裁决成立。
    add_comment(
        &store,
        done.id,
        Actor::admin("boss"),
        "已核实，副作用无影响，裁决通过",
    );
    let subtree = refresh(&store, &[done.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(
        !gaps.iter().any(|g| g.contains("④ ")),
        "admin 评论回应后 ④ 必须放行: {gaps:?}"
    );
    // 上面先行 admin 的单再补一条 admin 回应同样放行。
    add_comment(&store, other.id, Actor::admin("boss"), "补裁决：确认无影响");
    let subtree = refresh(&store, &[other.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    assert!(!gaps.iter().any(|g| g.contains("④ ")), "{gaps:?}");
    cleanup(&dir);
}

#[test]
fn entry_predicate_clears_on_inflight_children() {
    let (store, dir) = temp_store("entry-inflight-clear");
    // in_progress 子单：收口面 ①② 触发，入口面（③④⑤）必须放行——
    // in-flight 子单在场时缺陷闸/分流/返工链照常跑（零回归合同）。
    let flying = make_child(&store, "执行中");
    set_status(&store, flying.id, IssueStatus::InProgress);
    let subtree = refresh(&store, &[flying.id]);
    let full = evaluate_parent_finish(&store, &subtree);
    assert!(
        full.iter().any(|g| g.contains("① 子树存在未终态单据")),
        "收口面必须对 in_progress 子单触发 ①: {full:?}"
    );
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert!(
        entry.is_empty(),
        "入口面对 in_progress 子单必须放行: {entry:?}"
    );
    cleanup(&dir);
}

#[test]
fn entry_predicate_blocks_on_active_dispatch() {
    let (store, dir) = temp_store("entry-dispatch");
    let done = make_child(&store, "已完成但有新派发");
    set_status(&store, done.id, IssueStatus::Done);
    store
        .insert_dispatch("task-entry-1", done.id, "node-c", &Actor::agent("node-a"))
        .unwrap();
    let subtree = refresh(&store, &[done.id]);
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert!(
        entry.iter().any(|g| g.contains("③ 子树存在活跃派发")),
        "入口面必须对在途派发触发 ③: {entry:?}"
    );
    store
        .finish_dispatch("task-entry-1", crate::models::dispatch_state::DONE)
        .unwrap();
    let subtree = refresh(&store, &[done.id]);
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert!(entry.is_empty(), "派发终态后入口面必须放行: {entry:?}");
    cleanup(&dir);
}

#[test]
fn entry_predicate_blocks_on_pending_unknown() {
    let (store, dir) = temp_store("entry-unknown");
    let done = make_child(&store, "已完成存疑");
    set_status(&store, done.id, IssueStatus::Done);
    add_comment(
        &store,
        done.id,
        Actor::system("board-review"),
        &unknown_body(&["副作用落点不明"]),
    );
    let subtree = refresh(&store, &[done.id]);
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert!(
        entry
            .iter()
            .any(|g| g.contains("④ 存在未裁决 unknown 清单")),
        "入口面必须对未裁决 unknown 触发 ④: {entry:?}"
    );
    add_comment(&store, done.id, Actor::admin("boss"), "裁决：无影响");
    let subtree = refresh(&store, &[done.id]);
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert!(entry.is_empty(), "admin 裁决后入口面必须放行: {entry:?}");
    cleanup(&dir);
}

/// 机器销账通道（BUG 2026-12-01）：unknown 批次之后单据转入 done
/// （status_change 评论「X → done」）= 该批自动裁决，④ 放行；
/// admin 评论人工通道并行为真机同款双路径。
#[test]
fn done_transition_after_unknown_adjudicates_machine_side() {
    let (store, dir) = temp_store("cond4-done-machine");
    let child = make_child(&store, "评审落存疑后收货");
    // 批次落盘在先（评审 persist_unknowns 形态），此时未裁决 → ④ 触发。
    add_comment(
        &store,
        child.id,
        Actor::system("board-review"),
        &unknown_body(&["无法确认副作用清单完整"]),
    );
    let subtree = refresh(&store, &[child.id]);
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert!(
        entry.iter().any(|g| g.contains("④ ")),
        "done 之前的 unknown 批次必须触发 ④: {entry:?}"
    );
    // 验收通过收货（agent 转移 done，机器落 status_change「in_progress →
    // done」）→ 批次自动裁决，④ 放行；结构化投影同口径。
    set_status(&store, child.id, IssueStatus::Done);
    let subtree = refresh(&store, &[child.id]);
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert!(
        !entry.iter().any(|g| g.contains("④ ")),
        "done 定案必须机器销账放行 ④: {entry:?}"
    );
    let batches = pending_unknown_batches(&store, &subtree);
    assert!(
        batches.is_empty(),
        "done 定案后结构化投影不得再报待裁决批次: {batches:?}"
    );
    cleanup(&dir);
}

/// done 转移裁决只认「→ done」终段：中间态转移（in_progress → in_review
/// 等非 done 定案）不得销账；reopen 场景（批1 → done → 批2）批1 已销、
/// 批2 仍阻塞——时序天然隔离新旧批次。
#[test]
fn done_adjudication_requires_done_target_and_survives_reopen() {
    let (store, dir) = temp_store("cond4-done-reopen");
    let child = make_child(&store, "reopen 重审单");
    // 批1 落盘 → 进入 in_review（非 done 转移不得销账）。
    add_comment(
        &store,
        child.id,
        Actor::system("board-review"),
        &unknown_body(&["批1存疑甲"]),
    );
    set_status(&store, child.id, IssueStatus::InReview);
    let subtree = refresh(&store, &[child.id]);
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert!(
        entry.iter().any(|g| g.contains("批1存疑甲")),
        "非 done 转移不得销账: {entry:?}"
    );
    // 收货 done → 批1 销账；回滚重审后落批2 → 只有批2 阻塞。
    set_status(&store, child.id, IssueStatus::Done);
    store
        .rollback_done_to_in_review(child.id, "复评：回滚重审")
        .expect("rollback");
    add_comment(
        &store,
        child.id,
        Actor::system("board-review"),
        &unknown_body(&["批2存疑乙"]),
    );
    let subtree = refresh(&store, &[child.id]);
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    let c4 = entry
        .iter()
        .find(|g| g.contains("④ "))
        .expect("reopen 后未裁决批2必须触发 ④");
    assert!(c4.contains("批2存疑乙"), "{c4}");
    assert!(
        !c4.contains("批1存疑甲"),
        "已被 done 定案销掉的批1不得再进缺口: {c4}"
    );
    let batches = pending_unknown_batches(&store, &subtree);
    assert_eq!(batches.len(), 1, "只允许批2在册: {batches:?}");
    assert!(
        batches[0].items.iter().all(|x| x == "批2存疑乙"),
        "结构化投影只含批2: {batches:?}"
    );
    cleanup(&dir);
}

/// 入口面 ⑤ cancelled 缺口闸：cancelled 子单阻塞入口面（不烧 LLM token
/// 提前让位——范围缺口要人裁决，父单不进收口评审）。
#[test]
fn entry_predicate_blocks_on_cancelled_with_cond5_gap() {
    let (store, dir) = temp_store("entry-cancelled");
    let done = make_child(&store, "已完成");
    let gone = make_child(&store, "已取消");
    set_status(&store, done.id, IssueStatus::Done);
    set_status(&store, gone.id, IssueStatus::Cancelled);
    let subtree = refresh(&store, &[done.id, gone.id]);
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    let c5 = entry
        .iter()
        .find(|g| g.contains("⑤ "))
        .expect("cancelled 子单必须触发入口面 ⑤（范围缺口需人工裁决）");
    assert!(c5.contains(&gone.number), "{c5}");
    assert_eq!(entry.len(), 1, "只允许 ⑤ 在场: {entry:?}");
    cleanup(&dir);
}

/// ⑤ 辅助单豁免：修订单（origin 标记）/ 返工单（标题前缀）取消不算缺口
/// ——临时工序的正常收场，不阻塞父单收口；业务实单取消照常触发 ⑤。
#[test]
fn cancelled_auxiliary_children_do_not_trigger_cond5() {
    let (store, dir) = temp_store("cond5-aux");
    let done = make_child(&store, "已完成");
    let rework = make_child(&store, "返工：补差距");
    let order = store
        .create_issue(NewIssue {
            title: "修订单".to_string(),
            creator: Actor::agent("node-a"),
            origin: Some(crate::models::TaskOrigin {
                origin_type: crate::challenge::AMENDMENT_ORIGIN_TYPE.to_string(),
                origin_id: "NB-1".to_string(),
                origin_meta: Default::default(),
            }),
            ..NewIssue::default()
        })
        .unwrap();
    let real_gone = make_child(&store, "被取消的实单");
    set_status(&store, done.id, IssueStatus::Done);
    for id in [rework.id, order.id, real_gone.id] {
        set_status(&store, id, IssueStatus::Cancelled);
    }
    let subtree = refresh(&store, &[done.id, rework.id, order.id, real_gone.id]);
    let gaps = evaluate_parent_finish(&store, &subtree);
    let c5 = gaps
        .iter()
        .find(|g| g.contains("⑤ "))
        .expect("业务实单取消仍必须触发 ⑤（范围缺口需人工裁决）");
    assert!(c5.contains(&real_gone.number), "{c5}");
    assert!(
        !c5.contains(&rework.number) && !c5.contains(&order.number),
        "辅助单取消不得计入 ⑤: {c5}"
    );
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert_eq!(entry.len(), 1, "入口面同样只允许 ⑤ 在场: {entry:?}");
    cleanup(&dir);
}

/// ⑤ 辅助单豁免（全辅助）：子树只有 done 实单 + 取消的辅助单 = 全部
/// 条件满足，父单可正常收口。
#[test]
fn cancelled_auxiliary_only_subtree_passes_finish() {
    let (store, dir) = temp_store("cond5-aux-only");
    let done = make_child(&store, "已完成");
    let order = store
        .create_issue(NewIssue {
            title: "涟漪对账单".to_string(),
            creator: Actor::agent("node-a"),
            origin: Some(crate::models::TaskOrigin {
                origin_type: crate::challenge::RIPPLE_ORIGIN_TYPE.to_string(),
                origin_id: "NB-2".to_string(),
                origin_meta: Default::default(),
            }),
            ..NewIssue::default()
        })
        .unwrap();
    set_status(&store, done.id, IssueStatus::Done);
    set_status(&store, order.id, IssueStatus::Cancelled);
    let subtree = refresh(&store, &[done.id, order.id]);
    assert!(
        evaluate_parent_finish(&store, &subtree).is_empty(),
        "取消的辅助单不得阻塞收口"
    );
    cleanup(&dir);
}

#[test]
fn gap_comment_dedups_by_exact_content() {
    let (store, dir) = temp_store("gap-dedup");
    let parent = make_child(&store, "父单");
    let gaps = vec![
        "① 子树存在未终态单据：NB-2（in_progress）".to_string(),
        "④ 存在未裁决 unknown 清单：NB-2：副作用不明".to_string(),
    ];
    write_finish_gap_comment(&store, parent.id, &gaps).unwrap();
    write_finish_gap_comment(&store, parent.id, &gaps).unwrap();
    let comments = store.list_comments(parent.id).unwrap();
    let finish_comments: Vec<_> = comments
        .iter()
        .filter(|c| c.content.starts_with(FINISH_GAP_PREFIX))
        .collect();
    assert_eq!(
        finish_comments.len(),
        1,
        "同内容缺口评论必须去重: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // 清单变化 → 补写显形。
    let changed = vec!["① 子树存在未终态单据：NB-2（in_progress）".to_string()];
    write_finish_gap_comment(&store, parent.id, &changed).unwrap();
    let comments = store.list_comments(parent.id).unwrap();
    let finish_comments: Vec<_> = comments
        .iter()
        .filter(|c| c.content.starts_with(FINISH_GAP_PREFIX))
        .collect();
    assert_eq!(finish_comments.len(), 2, "内容变化必须补写");
    // 空清单不写。
    write_finish_gap_comment(&store, parent.id, &[]).unwrap();
    let comments = store.list_comments(parent.id).unwrap();
    assert_eq!(
        comments
            .iter()
            .filter(|c| c.content.starts_with(FINISH_GAP_PREFIX))
            .count(),
        2,
        "空清单不得产生新评论"
    );
    cleanup(&dir);
}

/// BUG-20261121-009 回归：③④ 读失败必须 fail-closed（宁阻塞不盲收口，
/// 与②同款公理）。修复前 ③ `get_active_dispatch` Err 被 `.ok().flatten()`
/// 当「无在途」、④ `list_comments` Err 被 `Err(_) => continue` 当「无未
/// 决」——三个调用方（cascade / parent_project×2）均直接消费谓词返回
/// 值，「保守面由调用方兜底」不实，dispatch/comment 表损坏时收口闸
/// fail-open。注入手段：第二 rusqlite 连接 DROP TABLE（WAL 下 DDL 跨连
/// 接可见，store 连接后续查询 = no such table Err）。
#[test]
fn read_failures_fail_closed_in_finish_predicates() {
    let (store, dir) = temp_store("cond34-read-fail");
    let done = make_child(&store, "已完成");
    set_status(&store, done.id, IssueStatus::Done);
    // 预置一批未裁决 unknown（正常态下 ④ 该触发）——读失败后不得因
    // Err 被当「无未决」而放行。
    add_comment(
        &store,
        done.id,
        Actor::system("board-review"),
        &unknown_body(&["副作用落点不明"]),
    );
    let subtree = refresh(&store, &[done.id]);
    assert!(
        evaluate_parent_finish(&store, &subtree)
            .iter()
            .any(|g| g.contains("④ "))
    );

    // 注入读失败：删 comment 表（④ + ②的读源）+ issue_dispatch 表（③的读源）。
    let db_path = dir.join("board.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch("DROP TABLE comment; DROP TABLE issue_dispatch;")
        .unwrap();
    drop(conn);

    let subtree = refresh(&store, &[done.id]);
    let full = evaluate_parent_finish(&store, &subtree);
    assert!(
        full.iter()
            .any(|g| g.contains("③ 子树存在活跃派发") && g.contains("dispatch 读取失败")),
        "③ 读失败必须保守按在途阻塞（fail-open = 在途工作被盲收口）: {full:?}"
    );
    assert!(
        full.iter()
            .any(|g| g.contains("④ 存在未裁决 unknown 清单") && g.contains("评论读取失败")),
        "④ 读失败必须保守按未决阻塞: {full:?}"
    );
    // 入口面同样 fail-closed（③④ 都在入口面）。
    let entry = evaluate_parent_entry_finish(&store, &subtree);
    assert!(
        entry
            .iter()
            .any(|g| g.contains("③ ") && g.contains("dispatch 读取失败")),
        "入口面 ③ 读失败必须阻塞: {entry:?}"
    );
    assert!(
        entry
            .iter()
            .any(|g| g.contains("④ ") && g.contains("评论读取失败")),
        "入口面 ④ 读失败必须阻塞: {entry:?}"
    );
    // 同源投影 pending_unknown_batches：读失败单跳过（诚实降级，
    // 不造假阳性——模块文档承诺，非 fail-open 放行语义）。
    assert!(
        pending_unknown_batches(&store, &subtree).is_empty(),
        "pending_unknown_batches 对读失败单跳过（与谓词保守降级同源）"
    );
    drop(store);
    cleanup(&dir);
}
