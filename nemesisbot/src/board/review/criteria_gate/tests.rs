//! criteria_gate 纯函数测试（评审闸/续跑编排面需 gateway 装配，归
//! standalone 真机验收；此处钉载荷纯逻辑）。

use super::payload_gaps;

#[test]
fn payload_gaps_extracted_from_prd_review_shape() {
    let payload: serde_json::Value = serde_json::json!({
        "origin": "prd_review",
        "gaps": ["AC-19 需要网络隔离（ADMIN=NO 无法安装）", "AC-22 证据树不含"],
        "intercepted": "auto_accept",
    });
    let gaps = payload_gaps(&payload);
    assert_eq!(gaps.len(), 2);
    assert!(gaps[0].contains("网络隔离"));
}

#[test]
fn payload_gaps_empty_or_corrupt_honest_empty() {
    // 空 gaps / 缺字段 / 非 JSON / gaps 非字符串数组 = 空集（不猜）。
    assert!(payload_gaps(&serde_json::json!({ "origin": "prd_review" })).is_empty());
    assert!(payload_gaps(&serde_json::json!({ "gaps": [] })).is_empty());
    assert!(payload_gaps(&serde_json::Value::Null).is_empty());
    assert!(payload_gaps(&serde_json::json!({ "gaps": [1, 2, 3] })).is_empty());
}

#[test]
fn payload_gaps_plan_confirm_shape_has_no_gaps_key_collision() {
    // plan_confirm 载荷 gaps 与 expansions 并存——gaps 提取只认 gaps 键，
    // expansions 不串（情况 2 的裁决面在 plan 臂，不混 prd 臂）。
    let payload: serde_json::Value = serde_json::json!({
        "origin": "plan_confirm",
        "gaps": ["用户点名 GUI 但宿主无显示环境"],
        "expansions": [{ "feature": "主题商店", "reason": "好看" }],
        "plan_id": "plan-1",
    });
    let gaps = payload_gaps(&payload);
    assert_eq!(gaps.len(), 1);
    assert!(gaps[0].contains("GUI"));
}
