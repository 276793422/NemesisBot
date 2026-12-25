use serde_json::json;

use crate::{
    act_schema, query_schema, required_args, route_act, route_query, route_tool, tools_json,
    ACT_ACTIONS, QUERY_ACTIONS,
};

fn tool_names() -> Vec<String> {
    tools_json()
        .as_array()
        .expect("tools_json 是数组")
        .iter()
        .map(|t| t["name"].as_str().expect("工具有 name").to_string())
        .collect()
}

fn tool_def(name: &str) -> serde_json::Value {
    tools_json()
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .cloned()
        .unwrap_or_else(|| panic!("工具表缺 {name}"))
}

#[test]
fn every_mcp_tool_routes() {
    // 每个无参工具按空参路由；带必填的工具喂最小合法参数
    let minimal = serde_json::json!({
        "text": "hi", "name": "wave", "x": 0.0, "y": 0.0, "dx": 1.0, "dy": 1.0,
        "kind": "happy", "joint": "head_yaw", "deg": 10.0, "part": "hair", "hex": "#112233",
        "key": "scale", "value": 1.0, "steps": [{"action": "wave"}],
    });
    for name in tool_names() {
        let line = route_tool(&name, &minimal).unwrap_or_else(|| panic!("{name} 路由失败"));
        let v: serde_json::Value = serde_json::from_str(&line).expect("命令行是 JSON");
        assert!(v["action"].as_str().is_some(), "{name} 命令行缺 action");
    }
}

#[test]
fn route_defaults_match_engine_defaults() {
    // 不带可选参数时沿用 MCP 语义的默认值（jump 6.0 是 MCP 路由的既定取值）
    let jump: serde_json::Value =
        serde_json::from_str(&route_tool("jump", &json!({})).unwrap()).unwrap();
    assert_eq!(
        jump,
        json!({"action": "jump", "height": 6.0, "dur_ms": 600.0})
    );

    let define: serde_json::Value = serde_json::from_str(
        &route_tool("define", &json!({"name": "greet", "steps": []})).unwrap(),
    )
    .unwrap();
    assert_eq!(define["desc"], "");
    assert_eq!(define["looped"], false);

    let set: serde_json::Value = serde_json::from_str(
        &route_tool("config_set", &json!({"key": "scale", "value": 1.2})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        set,
        json!({"action": "config_set", "key": "scale", "value": 1.2})
    );
}

#[test]
fn route_tool_rejects_unknown_and_malformed() {
    assert!(route_tool("no_such_tool", &json!({})).is_none());
    // 必填参数类型不对（text 不是串）→ None，而不是悄悄发一条缺字段的命令
    assert!(route_tool("say", &json!({"text": 42})).is_none());
    assert!(route_tool("config_set", &json!({"key": "scale"})).is_none());
}

#[test]
fn numeric_args_are_strict_not_silently_defaulted() {
    // BUG-20261224-006：必填数字给了非数字 / null → 整条指令不合法，
    // 不许悄悄按 0/缺省发出去（move_by dx="左" 静默变 0 = 假成功）
    assert!(route_tool("move_by", &json!({"dx": "左", "dy": 1})).is_none());
    assert!(route_tool("walk_to", &json!({"x": 1, "y": null})).is_none());
    assert!(route_tool("set_joint", &json!({"joint": "head_yaw", "deg": "直"})).is_none());
    let err = route_act("move_by", &json!({"dx": "左", "dy": 1})).unwrap_err();
    assert!(err.contains("参数类型不合法"), "{err}");

    // act 面上必填参数 null 算没填 →「缺少必填参数」
    let err = route_act("look", &json!({"x": null, "y": 0.5})).unwrap_err();
    assert!(err.contains("缺少必填参数 x"), "{err}");
    let err = route_act("move_by", &json!({})).unwrap_err();
    assert!(err.contains("缺少必填参数 dx"), "{err}");

    // 可选数字缺省 / null → 默认值不变；非数字 → 不合法
    let say: serde_json::Value =
        serde_json::from_str(&route_tool("say", &json!({"text": "你好", "dur_ms": null})).unwrap())
            .unwrap();
    assert_eq!(say["dur_ms"], 2000.0);
    let err = route_act("say", &json!({"text": "你好", "dur_ms": "很久"})).unwrap_err();
    assert!(err.contains("参数类型不合法"), "{err}");

    // config_set 的 value 允许显式 null（roam_area null=全部屏幕是文档行为）
    let set: serde_json::Value = serde_json::from_str(
        &route_tool("config_set", &json!({"key": "roam_area", "value": null})).unwrap(),
    )
    .unwrap();
    assert_eq!(set["value"], serde_json::Value::Null);
    let ok = route_act("config_set", &json!({"key": "roam_area", "value": null})).unwrap();
    assert!(ok.contains(r#""value":null"#), "{ok}");
}

#[test]
fn route_act_enforces_whitelist_and_required_args() {
    assert!(
        route_act("state", &json!({})).is_err(),
        "查询类动作不许走 act"
    );
    assert!(
        route_act("quit", &json!({})).is_err(),
        "quit 不在 act 白名单"
    );
    assert!(route_act("config_get", &json!({"key": "scale"})).is_err());

    let err = route_act("say", &json!({})).unwrap_err();
    assert!(err.contains("缺少必填参数 text"), "{err}");
    let err = route_act("set_color", &json!({"part": "hair"})).unwrap_err();
    assert!(err.contains("hex"), "{err}");

    let ok = route_act("say", &json!({"text": "你好"})).unwrap();
    assert!(ok.contains(r#""text":"你好""#), "{ok}");
}

#[test]
fn set_color_hex_must_be_rrggbb_format() {
    // BUG-20261224-006：hex 只查类型字符串还不够——"red"/坏长度/非十六进制
    // 字符不许入队假成功，必须给出 #RRGGBB 的诚实拒绝
    for bad in ["red", "#GGGGGG", "#FFF", "12345", "", "##", "#FF000!"] {
        let err = route_act("set_color", &json!({"part": "hair", "hex": bad})).unwrap_err();
        assert!(err.contains("#RRGGBB"), "坏色值 {bad:?} 应报格式: {err}");
    }
    // 非字符串 hex 同样拒绝
    let err = route_act("set_color", &json!({"part": "hair", "hex": 16711680})).unwrap_err();
    assert!(err.contains("#RRGGBB"), "{err}");

    // 合法形态照常入队（带 # 与不带 #、大小写混合）
    let ok = route_act("set_color", &json!({"part": "hair", "hex": "#FF0000"})).unwrap();
    assert!(ok.contains("\"hex\":\"#FF0000\""), "{ok}");
    let ok = route_act("set_color", &json!({"part": "eye", "hex": "00ff00"})).unwrap();
    assert!(ok.contains(r#""hex":"00ff00""#), "{ok}");
    let ok = route_act("set_color", &json!({"part": "skin", "hex": "#A1B2c3"})).unwrap();
    assert!(ok.contains("\"hex\":\"#A1B2c3\""), "{ok}");
}

#[test]
fn route_query_enforces_whitelist() {
    assert!(
        route_query("say", &json!({"text": "x"})).is_err(),
        "操作类动作不许走 query"
    );
    assert!(
        route_query("config_get", &json!({})).is_err(),
        "config_get 缺 key"
    );
    assert!(route_query("state", &json!({}))
        .unwrap()
        .contains(r#""action":"state""#));
    let list = route_query("list_actions", &json!({})).unwrap();
    assert!(list.contains(r#""action":"list""#), "{list}");
}

#[test]
fn action_briefs_cover_exactly_the_act_actions() {
    // briefs 是私有常量：经 act_schema 的 action.description 逐名核对
    let schema = act_schema();
    let description = schema["properties"]["action"]["description"]
        .as_str()
        .expect("action 有说明");
    for action in ACT_ACTIONS {
        assert!(
            description.contains(&format!("\n{action}：")),
            "action 说明缺 {action}"
        );
    }
    let lines = description.lines().count();
    assert_eq!(lines, ACT_ACTIONS.len() + 1, "说明行数 = 动作数 + 表头");
}

#[test]
fn act_schema_is_derived_from_the_tool_table() {
    let schema = act_schema();
    assert_eq!(
        schema["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .len(),
        ACT_ACTIONS.len()
    );
    assert_eq!(schema["required"], json!(["action"]));

    // 参数说明表与工具表派生出的参数集完全一致（加参数不写说明 / 说明指向不存在的参数都会红）
    let props = schema["properties"].as_object().unwrap();
    let mut derived: Vec<&str> = props
        .keys()
        .map(|k| k.as_str())
        .filter(|k| *k != "action")
        .collect();
    derived.sort_unstable();
    let mut expect: Vec<&str> = [
        "text", "dur_ms", "height", "style", "name", "x", "y", "dx", "dy", "kind", "joint", "deg",
        "part", "hex", "key", "value", "steps", "desc", "looped",
    ]
    .into_iter()
    .collect();
    expect.sort_unstable();
    assert_eq!(derived, expect);

    // 枚举取并集：style 横跨 sleep 与 pose；name 一边是姿势枚举一边是自由动作名 → 放开
    let style: Vec<&str> = props["style"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        style,
        [
            "stand",
            "coffin",
            "stand_coffin",
            "disco",
            "robot",
            "jiangshi"
        ]
    );
    assert!(props["name"].get("enum").is_none(), "name 不该带枚举");
    assert_eq!(
        props["kind"]["enum"],
        json!(["happy", "surprised", "sleepy"])
    );
    assert_eq!(props["steps"]["items"], json!({"type": "object"}));
    assert!(props["value"].get("type").is_none(), "value 是任意 JSON");
    assert!(props["x"]["description"]
        .as_str()
        .unwrap()
        .contains("适用：look/walk_to"));

    // 每个动作都在工具表里有定义可取（否则它的参数静默不进 schema）
    let actions_with_def = ACT_ACTIONS
        .iter()
        .filter(|a| {
            tools_json()
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == **a || (**a == "config_set" && t["name"] == "config"))
        })
        .count();
    assert_eq!(actions_with_def, ACT_ACTIONS.len());
}

#[test]
fn every_required_arg_is_a_declared_property() {
    for action in ACT_ACTIONS
        .iter()
        .copied()
        .chain(QUERY_ACTIONS.iter().copied())
    {
        for key in required_args(action) {
            let lookup = match action {
                "config_set" | "config_get" => "config",
                other => other,
            };
            let def = tool_def(lookup);
            assert!(
                def["inputSchema"]["properties"].get(*key).is_some(),
                "{action} 的必填参数 {key} 不在工具表属性里"
            );
        }
    }
}

#[test]
fn schema_stays_prompt_sized() {
    let act = act_schema().to_string();
    let query = query_schema().to_string();
    assert!(act.len() < 8_000, "act schema {} 字节", act.len());
    assert!(query.len() < 1_500, "query schema {} 字节", query.len());
}
