//! BUG-20261130-100：`effective_continuation_result` 四态单测。
//!
//! 四态均走「merge_real_tool_result → effective_continuation_result」
//! 组合链（与 bus.rs run_continuation_turn 步骤 4→5 的真实顺序一致）：
//! ① 快照槽位是占位 → merge 替换 → effective == 回灌内容（行为不变）；
//! ② 快照槽位已带真实结果 + 回灌 not-found → merge 拒替换（发现 G 护栏）
//!    → effective == 快照幸存结果（本 BUG 根治形态）；
//! ③ 快照槽位已带真实结果 + 回灌同内容 → 幂等 → effective == 该内容；
//! ④ 快照无同 id 槽位 → merge 末尾追加 → effective == 回灌内容（追加槽
//!    的内容恒等于回灌内容，兜底语义）。

use super::effective_continuation_result;
use super::merge_real_tool_result;
use crate::r#loop::LlmMessage;
use crate::types::TOOL_OUTCOME_UNKNOWN;

fn snapshot_with_tool_slot(id: &str, content: &str) -> Vec<LlmMessage> {
    vec![
        LlmMessage {
            role: "user".to_string(),
            content: "run the remote task".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        },
        LlmMessage {
            role: "assistant".to_string(),
            content: String::new(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        },
        LlmMessage {
            role: "tool".to_string(),
            content: content.to_string(),
            tool_calls: None,
            tool_call_id: Some(id.to_string()),
            reasoning_content: None,
            images: Vec::new(),
        },
    ]
}

/// ① 占位槽位被 merge 替换 → effective 恒等于回灌内容（旧行为不变）。
#[test]
fn placeholder_slot_replaced_effective_is_callback() {
    let merged = merge_real_tool_result(
        snapshot_with_tool_slot("tc1", &format!("[{TOOL_OUTCOME_UNKNOWN}] 任务结果未知")),
        "tc1",
        "审查完成：3 个问题".to_string(),
    );
    let effective = effective_continuation_result(&merged, "tc1", "审查完成：3 个问题");
    assert_eq!(effective, "审查完成：3 个问题");
}

/// ② 真实结果幸存 + 回灌 not-found → merge 拒替换 → effective 是幸存结果
/// （BUG-20261130-100 根治形态：活体装配不再被 not-found 冲掉真实结果）。
#[test]
fn real_result_survives_notfound_redelivery_effective_is_snapshot() {
    let merged = merge_real_tool_result(
        snapshot_with_tool_slot("tc2", "审查完成：3 个问题（真实结果）"),
        "tc2",
        "remote task not found".to_string(),
    );
    let effective = effective_continuation_result(&merged, "tc2", "remote task not found");
    assert_eq!(effective, "审查完成：3 个问题（真实结果）");
    assert_ne!(effective, "remote task not found");
}

/// ③ 真实结果 + 回灌同内容（迟到重发幂等）→ effective == 该内容。
#[test]
fn identical_redelivery_is_idempotent() {
    let merged = merge_real_tool_result(
        snapshot_with_tool_slot("tc3", "构建成功 exit 0"),
        "tc3",
        "构建成功 exit 0".to_string(),
    );
    let effective = effective_continuation_result(&merged, "tc3", "构建成功 exit 0");
    assert_eq!(effective, "构建成功 exit 0");
}

/// ④ 快照无同 id 槽位 → merge 追加 → effective == 回灌内容（兜底语义）。
#[test]
fn appended_slot_effective_is_callback() {
    let messages = vec![LlmMessage {
        role: "user".to_string(),
        content: "run the remote task".to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    }];
    let merged = merge_real_tool_result(messages, "tc4", "任务完成：42".to_string());
    let effective = effective_continuation_result(&merged, "tc4", "任务完成：42");
    assert_eq!(effective, "任务完成：42");
    // 追加产生的槽位内容与回灌内容逐字节一致（effective 取哪个都等价）。
    let slot = merged
        .iter()
        .find(|m| m.role == "tool" && m.tool_call_id.as_deref() == Some("tc4"))
        .expect("appended slot must exist");
    assert_eq!(slot.content, "任务完成：42");
}

/// 副态：同快照多个 tool 槽位时按 tool_call_id 精确取位，不串槽。
#[test]
fn multi_slot_lookup_is_precise_by_tool_call_id() {
    let mut snapshot = snapshot_with_tool_slot("tcA", "A 的真实结果");
    snapshot.push(LlmMessage {
        role: "tool".to_string(),
        content: format!("[{TOOL_OUTCOME_UNKNOWN}] B 未知"),
        tool_calls: None,
        tool_call_id: Some("tcB".to_string()),
        reasoning_content: None,
        images: Vec::new(),
    });
    let merged = merge_real_tool_result(snapshot, "tcB", "B 的新结果".to_string());
    // tcB 占位被替换 → tcB effective == 回灌内容
    assert_eq!(
        effective_continuation_result(&merged, "tcB", "B 的新结果"),
        "B 的新结果"
    );
    // tcA 槽位不受影响，若对 tcA 回灌 not-found → A 幸存
    let merged_a = merge_real_tool_result(merged, "tcA", "remote task not found".to_string());
    assert_eq!(
        effective_continuation_result(&merged_a, "tcA", "remote task not found"),
        "A 的真实结果"
    );
}
