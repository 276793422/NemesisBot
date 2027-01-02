//! goal_material 单测（捕获中截 / 键过滤 / 双层预算 / 读窥-清除语义）。

use super::*;
use std::sync::Arc;

/// 构造注册表（注入确定性时钟供 LRU 序断言）。
fn registry(clock: fn() -> i64) -> GoalMaterialRegistry {
    GoalMaterialRegistry {
        sessions: std::sync::Mutex::new(HashMap::new()),
        now_ms: clock,
    }
}

fn t0() -> i64 {
    0
}

fn rec_summary(reg: &GoalMaterialRegistry, sk: &str) -> Vec<String> {
    reg.snapshot(sk).iter().map(|r| r.call_id.clone()).collect()
}

#[test]
fn truncate_middle_small_input_verbatim() {
    // ≤ 预算和：原样返回，不打标记
    let s = "hello 世界"; // 11 bytes
    assert_eq!(truncate_middle(s, 3072, 4096), s);
    assert_eq!(truncate_middle("", 3072, 4096), "");
    // 恰好等于预算和（含标记体积）：原样
    let mk = nemesis_goals::TOOL_RESULT_MIDDLE_TRUNCATED_MARKER;
    let exact = "x".repeat(3072 + 4096 + mk.len());
    assert_eq!(truncate_middle(&exact, 3072, 4096), exact);
}

#[test]
fn truncate_middle_keeps_head_and_tail() {
    let head = "H".repeat(3072);
    let middle = "M".repeat(50_000);
    let tail = "T".repeat(4096);
    let s = format!("{head}{middle}{tail}");
    let out = truncate_middle(&s, 3072, 4096);
    // 头尾原样 + 中截标记
    assert!(out.starts_with(&head));
    assert!(out.ends_with(&tail));
    assert!(out.contains(nemesis_goals::TOOL_RESULT_MIDDLE_TRUNCATED_MARKER));
    // 体积收口在预算 + 标记
    let mk = nemesis_goals::TOOL_RESULT_MIDDLE_TRUNCATED_MARKER;
    assert!(out.len() <= 3072 + 4096 + mk.len());
    // 不含中段字符
    assert!(!out.contains("MMM"));
}

#[test]
fn truncate_middle_char_boundary_safe() {
    // 多字节字符横跨字节切点：切在边界内会 panic——floor/ceil 回退
    let long_cjk = "长".repeat(5000); // 15000 bytes
    let out = truncate_middle(&long_cjk, 1024, 1024);
    assert!(out.contains(nemesis_goals::TOOL_RESULT_MIDDLE_TRUNCATED_MARKER));
    // 头尾均可按 char 边界整解码（无 UFFFD 替换符 = 无撕裂）
    assert!(!out.contains('\u{FFFD}'));
}

#[test]
fn record_filters_excluded_session_keys() {
    let reg = registry(t0);
    reg.record("subagent:abc-123", "c1", "exec", "{}", true, "ok");
    reg.record("cluster_rpc:Node-B/task-9", "c2", "exec", "{}", true, "ok");
    // agent: 族照常
    reg.record("agent:main:session:s1", "c3", "exec", "{}", true, "ok");
    assert!(rec_summary(&reg, "subagent:abc-123").is_empty());
    assert!(rec_summary(&reg, "cluster_rpc:Node-B/task-9").is_empty());
    assert_eq!(rec_summary(&reg, "agent:main:session:s1"), ["c3"]);
    assert_eq!(reg.session_count(), 1);
}

#[test]
fn record_truncates_and_preserves_order() {
    let reg = registry(t0);
    let big_result = "R".repeat(20_000);
    let big_args = "A".repeat(20_000);
    reg.record(
        "agent:main:session:s1",
        "c1",
        "exec",
        &big_args,
        true,
        &big_result,
    );
    reg.record(
        "agent:main:session:s1",
        "c2",
        "read_file",
        "{}",
        false,
        "Tool error: gone",
    );
    let snap = reg.snapshot("agent:main:session:s1");
    assert_eq!(snap.len(), 2);
    // 时序（旧→新）
    assert_eq!(snap[0].call_id, "c1");
    assert_eq!(snap[1].call_id, "c2");
    // 成败单值捕获
    assert!(snap[0].ok);
    assert!(!snap[1].ok);
    // args 中截 4KB 帽、result 中截 ≤ 头3K+标记+尾4K
    let mk = nemesis_goals::TOOL_RESULT_MIDDLE_TRUNCATED_MARKER;
    assert!(snap[0].args.len() <= 2048 + 2048 + mk.len());
    assert!(snap[0].args.starts_with("AAA"));
    assert!(snap[0].result.len() <= 3072 + 4096 + mk.len());
    assert!(snap[0].result.contains(mk));
    // 小结果原样（不打标记）
    assert_eq!(snap[1].result, "Tool error: gone");
}

#[test]
fn session_budget_evicts_oldest_records() {
    let reg = registry(t0);
    // 每条记录 ≈ 1KB+开销，写 300 条 → 总量 ≈ 300KB > 256KB 预算 →
    // 最旧被逐出，剩余体量收在预算内
    for i in 0..300 {
        reg.record(
            "agent:main:session:s1",
            &format!("c{i}"),
            "exec",
            "{}",
            true,
            &"x".repeat(1024),
        );
    }
    let snap = reg.snapshot("agent:main:session:s1");
    assert!(
        snap.len() < 300,
        "预算应逐出部分旧记录，实得 {}",
        snap.len()
    );
    // 逐出的是最旧（头部）
    assert_eq!(snap[0].call_id, format!("c{}", 300 - snap.len()));
    assert_eq!(snap.last().unwrap().call_id, "c299");
    // 逐出后总字节 ≤ 预算（单条 1050B：最后一批 ≤ 256KB/1050 ≈ 250 条）
    let total: usize = snap
        .iter()
        .map(|r| r.call_id.len() + r.tool.len() + r.args.len() + r.result.len() + 16)
        .sum();
    assert!(total <= 256 * 1024, "逐出后总量超预算：{total}");
}

#[test]
fn clear_removes_whole_session_buffer() {
    let reg = registry(t0);
    reg.record("agent:main:session:s1", "c1", "exec", "{}", true, "ok");
    assert_eq!(reg.session_count(), 1);
    reg.clear("agent:main:session:s1");
    assert!(reg.snapshot("agent:main:session:s1").is_empty());
    assert_eq!(reg.session_count(), 0);
    // 清不存在的会话 = no-op
    reg.clear("agent:main:session:none");
}

#[test]
fn snapshot_does_not_clear() {
    // 读窥语义：evaluate 无结论路径不消费——重复 snapshot 幂等
    let reg = registry(t0);
    reg.record("agent:main:session:s1", "c1", "exec", "{}", true, "ok");
    let a = rec_summary(&reg, "agent:main:session:s1");
    let b = rec_summary(&reg, "agent:main:session:s1");
    assert_eq!(a, b);
    assert_eq!(a, ["c1"]);
}

#[test]
fn session_count_lru_evicts_stale_buffers() {
    // 超过 MAX_SESSIONS → 逐出发生、总量收在上界内、当前（最新触碰）会话
    // 存活。时钟恒定（t0）时逐出顺序不确定（HashMap 序），断言只钉不变量
    // 不钉具体受害者——受害者确定性归时钟注入（生产 = 真实时钟单调）。
    let reg = registry(t0);
    for i in 0..130 {
        reg.record(
            &format!("agent:main:session:sk{i}"),
            "c1",
            "exec",
            "{}",
            true,
            "ok",
        );
    }
    assert!(
        reg.session_count() <= MAX_SESSIONS,
        "会话数上限失效：{}",
        reg.session_count()
    );
    // 当前会话（最新触碰）存活
    assert_eq!(reg.snapshot("agent:main:session:sk129").len(), 1);
}

#[test]
fn concurrent_sessions_isolated() {
    let reg = Arc::new(registry(t0));
    reg.record("agent:main:session:a", "c1", "exec", "{}", true, "A-ok");
    reg.record("agent:main:session:b", "c2", "exec", "{}", true, "B-ok");
    assert_eq!(rec_summary(&reg, "agent:main:session:a"), ["c1"]);
    assert_eq!(rec_summary(&reg, "agent:main:session:b"), ["c2"]);
    // 清 a 不影响 b
    reg.clear("agent:main:session:a");
    assert_eq!(rec_summary(&reg, "agent:main:session:b"), ["c2"]);
}
