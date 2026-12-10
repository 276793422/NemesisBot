//! board.challenge 三键回归锁（挑战回路计划批 5）：显式值反序列化 /
//! 缺段缺省 / 序列化 round-trip 保真。

use nemesis_config::BoardFlagConfig;

#[test]
fn challenge_keys_deserialize_default_and_roundtrip() {
    // 显式三键生效。
    let flags: BoardFlagConfig = serde_json::from_str(
        r#"{"challenge":{"max_chains_per_project":7,"max_chains_per_issue":3,"replan_min_scope":4}}"#,
    )
    .unwrap();
    assert_eq!(flags.challenge.max_chains_per_project, 7);
    assert_eq!(flags.challenge.max_chains_per_issue, 3);
    assert_eq!(flags.challenge.replan_min_scope, 4);

    // 缺段 = 缺省（5/2/2）。
    let d = BoardFlagConfig::default();
    assert_eq!(d.challenge.max_chains_per_project, 5);
    assert_eq!(d.challenge.max_chains_per_issue, 2);
    assert_eq!(d.challenge.replan_min_scope, 2);

    // 序列化 round-trip 保真（config.json 写回路径不吞键）。
    let text = serde_json::to_string(&flags).unwrap();
    let back: BoardFlagConfig = serde_json::from_str(&text).unwrap();
    assert_eq!(back.challenge.max_chains_per_project, 7);
    assert_eq!(back.challenge.max_chains_per_issue, 3);
    assert_eq!(back.challenge.replan_min_scope, 4);
}
