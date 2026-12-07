//! board.escalation 双键回归锁（统一异常处置工作流批 3 收尾）：显式值
//! 反序列化 / 缺段缺省（与决策表 EscalationState::default() 逐值相等）/
//! 序列化 round-trip 保真。

use nemesis_config::BoardFlagConfig;

#[test]
fn escalation_keys_deserialize_default_and_roundtrip() {
    // 显式双键生效。
    let flags: BoardFlagConfig = serde_json::from_str(
        r#"{"escalation":{"max_replan_rounds":4,"max_project_replan_rounds":2}}"#,
    )
    .unwrap();
    assert_eq!(flags.escalation.max_replan_rounds, 4);
    assert_eq!(flags.escalation.max_project_replan_rounds, 2);

    // 缺段 = 缺省（2/1，与 nemesis_board::disposition::EscalationState
    // Default 的②③级预算逐值相等——缺省不引入第二套隐含语义）。
    let d = BoardFlagConfig::default();
    assert_eq!(d.escalation.max_replan_rounds, 2);
    assert_eq!(d.escalation.max_project_replan_rounds, 1);

    // 序列化 round-trip 保真（config.json 写回路径不吞键）。
    let text = serde_json::to_string(&flags).unwrap();
    let back: BoardFlagConfig = serde_json::from_str(&text).unwrap();
    assert_eq!(back.escalation.max_replan_rounds, 4);
    assert_eq!(back.escalation.max_project_replan_rounds, 2);
}
