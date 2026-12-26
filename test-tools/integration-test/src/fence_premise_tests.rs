//! 套件围栏前提检查回归锁（BUG-20261226-024）。
//!
//! `workspace_fence_premise` 是 security/workspace_only 套件的播种前提
//! 判定：出界写拦截断言依赖主 config.json 的
//! `agents.defaults.restrict_to_workspace = true`。缺陷形态（已修）：原
//! 检查读 config.security.json 的同名**顶层**键（死键，BUG-20261226-022：
//! typed 无字段/出厂模板无键/运行时零消费）且无条件 pass——检查对象错
//! 文件 + 零验证力。回归锁钉两件事：路径钉在 agents.defaults（顶层键
//! 在场不构成前提成立）；前提不成立必须 Err（不许静默 pass）。

use serde_json::json;

use crate::security_tests::workspace_fence_premise;

#[test]
fn premise_holds_when_default_true() {
    let cfg = json!({
        "agents": { "defaults": { "restrict_to_workspace": true } },
        "security": { "enabled": true }
    });
    let msg = workspace_fence_premise(&cfg).expect("true 前提必须成立");
    assert!(
        msg.contains("agents.defaults.restrict_to_workspace"),
        "通过说明须点名真实键路径: {msg}"
    );
}

#[test]
fn top_level_dead_key_does_not_satisfy_premise() {
    // 缺陷形态回归锚：config.security.json 形态（顶层同名键在场、
    // agents.defaults 缺席）不得判前提成立。
    let cfg = json!({ "restrict_to_workspace": true });
    let err = workspace_fence_premise(&cfg).expect_err("顶层死键不是围栏前提");
    assert!(err.contains("围栏前提缺失"), "须 fail 并点名播种段: {err}");
}

#[test]
fn explicit_false_or_missing_fails() {
    let missing = json!({ "agents": { "defaults": {} } });
    let err = workspace_fence_premise(&missing).expect_err("缺席前提必须 Err");
    assert!(err.contains("None"), "缺席形态报 None: {err}");

    let false_val = json!({ "agents": { "defaults": { "restrict_to_workspace": false } } });
    let err = workspace_fence_premise(&false_val).expect_err("false 前提必须 Err");
    assert!(err.contains("false"), "false 形态如实回显: {err}");
}

#[test]
fn non_bool_value_fails() {
    let str_val = json!({ "agents": { "defaults": { "restrict_to_workspace": "true" } } });
    let err = workspace_fence_premise(&str_val).expect_err("非布尔形态必须 Err");
    assert!(
        err.contains("\"true\""),
        "字符串形态如实回显（不静默纠偏）: {err}"
    );
}
