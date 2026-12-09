//! state 文本闸单测（独立文件纪律——生产文件零内联测试）：
//! goal（`LoopState::new`）与进度条目（`push_progress`）超长封顶。
//!
//! 背景（BUG-20261128-012）：无界资源族——loops 模块（2026-11-17）落地
//! 晚于 R272 无界资源普查（2026-10-30），入口曾无长度闸；4000 字符与
//! goals gate 评估材料封顶同族口径。消费侧（唤醒消息对存量超长文件的
//! 兜底）见 wake_tests。

use crate::state::{wall_clock_elapsed_secs, LoopState};

// 预期封顶值（字面量钉死契约值；实现侧常量漂移会被这里抓住）。
const EXPECTED_CAP: usize = 4000;
const CAP_MARKER: &str = "…（截断）";

#[test]
fn new_caps_oversize_goal() {
    let st = LoopState::new(
        "L1".to_string(),
        "G".repeat(5000),
        "agent:main:session:a".to_string(),
        0,
    );
    let n = st.goal.chars().count();
    assert!(
        n <= EXPECTED_CAP + CAP_MARKER.chars().count(),
        "goal 未封顶：{n} chars"
    );
    assert!(
        st.goal.starts_with(&"G".repeat(EXPECTED_CAP)),
        "封顶应保留头部"
    );
    assert!(st.goal.ends_with(CAP_MARKER), "封顶应带截断标记");
}

#[test]
fn push_progress_caps_oversize_entry() {
    let mut st = LoopState::new(
        "L1".to_string(),
        "ok".to_string(),
        "agent:main:session:a".to_string(),
        0,
    );
    st.push_progress(1, "N".repeat(5000));
    let last = st.progress_log.last().expect("entry 存在");
    let n = last.text.chars().count();
    assert!(
        n <= EXPECTED_CAP + CAP_MARKER.chars().count(),
        "进度条目未封顶：{n} chars"
    );
    assert!(last.text.ends_with(CAP_MARKER), "封顶应带截断标记");
}

#[test]
fn short_texts_pass_through() {
    let st = LoopState::new(
        "L1".to_string(),
        "每天站会前整理看板".to_string(),
        "agent:main:session:a".to_string(),
        0,
    );
    assert_eq!(st.goal, "每天站会前整理看板");
    let mut st = st;
    st.push_progress(1, "完成一步");
    assert_eq!(st.progress_log[0].text, "完成一步");
}

// ── 墙钟已耗换算（BUG-20261129-032 单一真相源）────────────────────

#[test]
fn wall_clock_elapsed_secs_positive_with_second_floor() {
    // 毫秒截到秒：99999ms = 99s，100000ms = 100s（预算闸 >= 判定同口径）。
    assert_eq!(wall_clock_elapsed_secs(0, 99_999), 99);
    assert_eq!(wall_clock_elapsed_secs(0, 100_000), 100);
    assert_eq!(wall_clock_elapsed_secs(1_000, 6_500), 5);
}

#[test]
fn wall_clock_elapsed_secs_clamps_clock_skew() {
    // 时钟倒挂（now < started）钳 0：与 budget_exhausted 既有 max(0) 语义
    // 一致，不得负数回绕成巨值把预算闸误触。
    assert_eq!(wall_clock_elapsed_secs(10_000, 9_999), 0);
    assert_eq!(wall_clock_elapsed_secs(5_000, 5_000), 0);
}

// ── created_by 创建者二分（2026-12-09 收编）────────────────────────

#[test]
fn created_by_defaults_to_user_and_serde_compat() {
    use crate::state::LoopCreator;

    // `LoopState::new` 默认 user（人创建）；agent create 显式置 agent。
    let st = LoopState::new(
        "L1".to_string(),
        "ok".to_string(),
        "agent:main:session:a".to_string(),
        0,
    );
    assert_eq!(st.created_by, LoopCreator::User);
    assert_eq!(st.created_by.as_str(), "user");

    // 存量兼容：升级前落盘的旧状态文件缺 `created_by` 键 → 反序列化
    // 回落 user（agent 不可删，安全侧倾斜）——这是删除闸的正确性前提。
    let legacy = serde_json::json!({
        "id": "L1",
        "goal": "旧 loop",
        "session_key": "agent:main:session:a",
        "status": "active",
        "budget": {},
        "spent": {},
        "started_at_ms": 0,
        "updated_at_ms": 0
    });
    let parsed: LoopState = serde_json::from_value(legacy).unwrap();
    assert_eq!(parsed.created_by, LoopCreator::User);

    // round-trip：agent 创建的写盘读回仍是 agent。
    let mut mine = LoopState::new(
        "L2".to_string(),
        "ok".to_string(),
        "agent:main:session:a".to_string(),
        0,
    );
    mine.created_by = LoopCreator::Agent;
    let back: LoopState = serde_json::from_value(serde_json::to_value(&mine).unwrap()).unwrap();
    assert_eq!(back.created_by, LoopCreator::Agent);
}
