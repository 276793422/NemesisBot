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
