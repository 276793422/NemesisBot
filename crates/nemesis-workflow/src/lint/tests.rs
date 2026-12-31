//! lint 规则单测——自生产文件内联测试外置（2026-09-23，
//! check-inline-tests 纪律；原内联模块随 faed9364 引入，用例随
//! e16a4702 增补，外置时一并纳入）。

use super::*;
use crate::types::{NodeDef, TriggerConfig};
use std::collections::HashMap;

fn wf(nodes: Vec<NodeDef>, triggers: Vec<TriggerConfig>) -> Workflow {
    Workflow {
        name: "t".into(),
        description: String::new(),
        version: "1.0.0".into(),
        triggers,
        nodes,
        edges: Vec::new(),
        variables: HashMap::new(),
        metadata: HashMap::new(),
    }
}

fn node(id: &str, node_type: &str, config: serde_json::Value) -> NodeDef {
    NodeDef {
        id: id.into(),
        node_type: node_type.into(),
        config: serde_json::from_value(config).unwrap(),
        depends_on: Vec::new(),
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }
}

#[test]
fn l1_small_llm_max_tokens_warns() {
    let w = wf(
        vec![node(
            "n1",
            "llm",
            serde_json::json!({"prompt": "p", "max_tokens": 200}),
        )],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("n1") && warnings[0].contains("max_tokens=200"));
}

#[test]
fn l1_adequate_max_tokens_and_missing_key_stay_silent() {
    let w = wf(
        vec![
            node(
                "n1",
                "llm",
                serde_json::json!({"prompt": "p", "max_tokens": 2000}),
            ),
            node("n2", "llm", serde_json::json!({"prompt": "p"})),
        ],
        vec![],
    );
    let warnings = lint(&w);
    // 只剩 triggers 为空这一条
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("触发器"));
}

#[test]
fn l2_empty_triggers_warn_once() {
    let w = wf(
        vec![node("n1", "http", serde_json::json!({"url": "https://x"}))],
        vec![],
    );
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("run_now"));
}

#[test]
fn l3_embedded_credential_reference_warns() {
    let w = wf(
        vec![node(
            "h",
            "http",
            serde_json::json!({
                "url": "https://api.example.com?token=env:TOKEN",
                "headers": {"Authorization": "Bearer vault:tok", "X-Ok": "vault:whole"}
            }),
        )],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    // url 内嵌 env: + Authorization 内嵌 vault: 各一条；X-Ok 整值合法
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings.iter().any(|w| w.contains("url")));
    assert!(warnings.iter().any(|w| w.contains("headers.Authorization")));
}

#[test]
fn l4_tier_name_as_model_warns_real_model_stays_silent() {
    let w = wf(
        vec![
            node(
                "n1",
                "llm",
                serde_json::json!({"prompt": "p", "model": "small"}),
            ),
            node(
                "n2",
                "llm",
                serde_json::json!({"prompt": "p", "model": "zhipu/glm-5.3-flash"}),
            ),
            node(
                "n3",
                "llm",
                serde_json::json!({"prompt": "p", "model": "gemini-2.5-pro"}),
            ),
        ],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    // 只有 n1 的档位名触发；真名（含档位词的完整模型名）不误报
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("n1") && warnings[0].contains("档位名"),
        "{warnings:?}"
    );
}

#[test]
fn l5_output_placeholder_typo_warns_with_field_guidance() {
    let w = wf(
        vec![
            node(
                "s",
                "llm",
                serde_json::json!({"prompt": "汇总：{{fetch_todo.output}}"}),
            ),
            node(
                "h",
                "http",
                serde_json::json!({"url": "https://x?p={{a.output}}"}),
            ),
        ],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    for w in &warnings {
        assert!(
            w.contains("output 不是输出字段名") && w.contains("{{节点id."),
            "{w}"
        );
    }
    assert!(warnings[0].contains("s") && warnings[0].contains("prompt"));
    assert!(warnings[1].contains("h") && warnings[1].contains("url"));
}

#[test]
fn l5_correct_field_references_stay_silent() {
    let w = wf(
        vec![node(
            "s",
            "llm",
            serde_json::json!({
                "prompt": "汇总：{{fetch_todo.body}} / {{fetch_todo}} / {{user_name}}"
            }),
        )],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    assert!(lint(&w).is_empty(), "{:?}", lint(&w));
}

/// 回归（E 级复核实测）：条件边引用 condition 节点幻觉字段
/// `{{check.passed}}`（实际输出字段是 `condition_result`）当轮预警。
#[test]
fn l6_condition_edge_hallucinated_field_warns() {
    let mut w = wf(
        vec![
            node("check", "condition", serde_json::json!({})),
            node(
                "ok",
                "transform",
                serde_json::json!({"expression": "identity", "input": "x"}),
            ),
        ],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    w.edges = vec![crate::types::Edge {
        from_node: "check".into(),
        to_node: "ok".into(),
        condition: Some("!{{check.passed}}".into()),
    }];
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("check→ok")
            && warnings[0].contains("check.passed")
            && warnings[0].contains("{{check.condition_result}}"),
        "{warnings:?}"
    );
}

/// 不误伤：真实字段、取反、非 condition 节点的字段、变量引用。
#[test]
fn l6_correct_condition_refs_stay_silent() {
    let mut w = wf(
        vec![
            node("check", "condition", serde_json::json!({})),
            node("fetch", "http", serde_json::json!({"url": "https://x"})),
        ],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    w.edges = vec![
        crate::types::Edge {
            from_node: "check".into(),
            to_node: "fetch".into(),
            condition: Some("{{check.condition_result}}".into()),
        },
        crate::types::Edge {
            from_node: "fetch".into(),
            to_node: "check".into(),
            condition: Some("{{fetch.status_code}} == 200 && !{{skip}}".into()),
        },
        crate::types::Edge {
            from_node: "payload".into(),
            to_node: "fetch".into(),
            condition: Some("{{payload.value}}".into()),
        },
    ];
    assert!(lint(&w).is_empty(), "{:?}", lint(&w));
}

/// 回归（缺陷 15 同类清账）：condition / loop 节点自身的 condition
/// 表达式引用 condition 节点幻觉字段，与条件边同等草稿期预警（此前
/// lint_edge_conditions 只扫 edges，节点表达式零预警）。
#[test]
fn l6_condition_and_loop_node_expressions_hallucinated_field_warns() {
    let w = wf(
        vec![
            node("check", "condition", serde_json::json!({})),
            node(
                "gate",
                "condition",
                serde_json::json!({"condition": "!{{check.passed}}"}),
            ),
            node(
                "n1",
                "loop",
                serde_json::json!({
                    "max_iterations": 3,
                    "condition": "{{check.passed}} != \"x\"",
                    "nodes": []
                }),
            ),
        ],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].contains("节点 gate（condition）的 condition 表达式")
            && warnings[0].contains("check.passed")
            && warnings[0].contains("{{check.condition_result}}"),
        "{warnings:?}"
    );
    assert!(
        warnings[1].contains("节点 n1（loop）的 condition 表达式")
            && warnings[1].contains("check.passed"),
        "{warnings:?}"
    );
}

/// 不误伤：condition / loop 表达式引用真实字段或变量保持静默。
#[test]
fn l6_node_expression_correct_refs_stay_silent() {
    let w = wf(
        vec![
            node("check", "condition", serde_json::json!({})),
            node(
                "gate",
                "condition",
                serde_json::json!({"condition": "{{check.condition_result}}"}),
            ),
            node(
                "n1",
                "loop",
                serde_json::json!({
                    "max_iterations": 3,
                    "condition": "{{attempts}} < 5",
                    "nodes": []
                }),
            ),
        ],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    assert!(lint(&w).is_empty(), "{:?}", lint(&w));
}

/// BUG-20261126-088 回归：条件边 / condition / loop 表达式里的 padded
/// 占位符（`{{ flag }}`，Go template / Jinja 书写习惯）草稿期预警——
/// exact-match 契约（不 trim）下运行期必然解析不到，此前 lint 静默放行、
/// 运行期可证伪性 Err 把原因错怪到本无问题的节点 id/字段名。两处站点
/// （条件边 + 节点表达式）各出一条，字段拼写正确时不与幻觉规则叠加。
#[test]
fn l7_padded_placeholder_warns_on_edge_and_node_expressions() {
    let mut w = wf(
        vec![
            node("check", "condition", serde_json::json!({})),
            node(
                "ok",
                "transform",
                serde_json::json!({"expression": "identity", "input": "x"}),
            ),
            node(
                "gate",
                "condition",
                serde_json::json!({"condition": "{{ flag }} == \"yes\""}),
            ),
        ],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    w.edges = vec![crate::types::Edge {
        from_node: "check".into(),
        to_node: "ok".into(),
        condition: Some("{{ check.condition_result }}".into()),
    }];
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].contains("条件边 check→ok")
            && warnings[0].contains("{{ check.condition_result }}")
            && warnings[0].contains("exact-match"),
        "{warnings:?}"
    );
    assert!(
        warnings[1].contains("节点 gate（condition）的 condition 表达式")
            && warnings[1].contains("{{ flag }}"),
        "{warnings:?}"
    );
}

/// 不误伤（BUG-20261126-088 配套）：无空白占位符与全空白占位符
/// （`{{ }}`，trim 后空键，非 padded 形态）都保持静默。
#[test]
fn l7_unpadded_and_empty_placeholders_stay_silent() {
    let mut w = wf(
        vec![
            node("check", "condition", serde_json::json!({})),
            node(
                "ok",
                "transform",
                serde_json::json!({"expression": "identity", "input": "x"}),
            ),
        ],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    w.edges = vec![
        crate::types::Edge {
            from_node: "check".into(),
            to_node: "ok".into(),
            condition: Some("{{check.condition_result}}".into()),
        },
        crate::types::Edge {
            from_node: "ok".into(),
            to_node: "check".into(),
            condition: Some("{{ }} == 1".into()),
        },
    ];
    assert!(lint(&w).is_empty(), "{:?}", lint(&w));
}

#[test]
fn no_warnings_for_clean_workflow() {
    let w = wf(
        vec![node(
            "h",
            "http",
            serde_json::json!({
                "url": "https://api.example.com",
                "headers": {"Authorization": "vault:tok"}
            }),
        )],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    assert!(lint(&w).is_empty(), "{:?}", lint(&w));
}

// BUG-20261129-006：loop mode 词表 lint（执行器只认 counter/foreach，
// 旧能力表曾承诺 counter/list——非法值静默按 counter 空转，validate
// 不校验 mode）。三条：非法值预警 / foreach 缺 items 预警 / 合法值零噪声。

#[test]
fn l_loop_mode_invalid_value_warns() {
    let w = wf(
        vec![node(
            "n1",
            "loop",
            serde_json::json!({"mode": "list", "items": "{{up.list}}", "nodes": []}),
        )],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("n1")
            && warnings[0].contains("list")
            && warnings[0].contains("foreach"),
        "warning 必须点名节点与非法值并给出合法词表: {}",
        warnings[0]
    );
}

#[test]
fn l_loop_mode_foreach_missing_items_warns() {
    let w = wf(
        vec![node(
            "n1",
            "loop",
            serde_json::json!({"mode": "foreach", "nodes": []}),
        )],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("n1") && warnings[0].contains("items"),
        "foreach 缺 items 必须预警静默 0 轮空转: {}",
        warnings[0]
    );
}

#[test]
fn l_loop_mode_valid_values_no_warning() {
    // counter 缺省 / counter 显式 / foreach 带 items——三种合法形态都
    // 不产生 mode 相关 warning。
    for config in [
        serde_json::json!({"nodes": []}),
        serde_json::json!({"mode": "counter", "nodes": []}),
        serde_json::json!({"mode": "foreach", "items": [1, 2], "nodes": []}),
    ] {
        let w = wf(
            vec![node("n1", "loop", config.clone())],
            vec![TriggerConfig {
                trigger_type: "cron".into(),
                config: HashMap::new(),
            }],
        );
        assert!(lint(&w).is_empty(), "config={config}: {:?}", lint(&w));
    }
}

// BUG-20261129-007（F4）：NodeDef.timeout 契约是 Go 形态，parse_duration 是
// 真子集（复数/复合/毫秒/天全拒），timeout_duration() 对解析失败静默落
// None = 节点无限超时零预警。草稿期点名让作者当轮自纠。

#[test]
fn l_timeout_unparsable_forms_warn() {
    for t in ["1.5s", "2m30s", "500ms", "30d", "abc"] {
        let mut n = node("n1", "http", serde_json::json!({"url": "https://x"}));
        n.timeout = Some(t.into());
        let w = wf(
            vec![n],
            vec![TriggerConfig {
                trigger_type: "cron".into(),
                config: HashMap::new(),
            }],
        );
        let warnings = lint(&w);
        assert_eq!(warnings.len(), 1, "timeout={t:?}: {warnings:?}");
        assert!(
            warnings[0].contains("n1") && warnings[0].contains(t) && warnings[0].contains("不限时"),
            "warning 必须点名节点、原文值并说明静默不限时后果: {}",
            warnings[0]
        );
    }
}

#[test]
fn l_timeout_parsable_and_zero_stay_silent() {
    // 可解析形态（"30s"/"90"）与零时长（"0"/"0s"——成功解析 + 刻意不限
    // 语义，types 消费缝 doc 钉定）都不预警；timeout 缺席同样不预警。
    // 反向锚：修复不得把合法/零时长形态误伤。
    for t in [
        None,
        Some("30s".to_string()),
        Some("90".to_string()),
        Some("0".to_string()),
        Some("0s".to_string()),
    ] {
        let mut n = node("n1", "http", serde_json::json!({"url": "https://x"}));
        n.timeout = t.clone();
        let w = wf(
            vec![n],
            vec![TriggerConfig {
                trigger_type: "cron".into(),
                config: HashMap::new(),
            }],
        );
        assert!(lint(&w).is_empty(), "timeout={t:?}: {:?}", lint(&w));
    }
}

// BUG-20261129-008（F5）+ B62（2026-12-27）死配置面收口：复合节点
// （loop/parallel）内联子节点的 retry_count/timeout 已在内联执行中生效
// （scheduler 同源 execute_node_with_retry_timeout 共用函数）——不再预警；
// depends_on（不影响 loop 数组顺序 / parallel 并发）与 is_terminal（不
// 产生输出合并）仍是死字段——草稿期点名让作者当轮自纠。

#[test]
fn l_composite_child_retry_timeout_now_live_no_warning() {
    // B62：子节点 retry_count/timeout 生效，不再预警（收口回归锁）。
    let loop_node = node(
        "lp",
        "loop",
        serde_json::json!({
            "mode": "counter",
            "nodes": [
                {"id": "c1", "node_type": "delay", "config": {"seconds": 0},
                 "retry_count": 3, "timeout": "30s"}
            ]
        }),
    );
    let par_node = node(
        "pp",
        "parallel",
        serde_json::json!({
            "branches": [
                {"id": "b1", "node_type": "delay", "config": {"seconds": 0},
                 "retry_count": 2, "timeout": "1m"}
            ]
        }),
    );
    let w = wf(
        vec![loop_node, par_node],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    assert!(lint(&w).is_empty(), "{:?}", lint(&w));
}

#[test]
fn l_composite_child_dead_fields_warn() {
    // depends_on / is_terminal 仍是死字段（B62 只收口 retry_count/timeout）。
    let loop_node = node(
        "lp",
        "loop",
        serde_json::json!({
            "mode": "counter",
            "nodes": [
                {"id": "c1", "node_type": "delay", "config": {"seconds": 0},
                 "depends_on": ["x"], "is_terminal": true},
                {"id": "c2", "node_type": "delay", "config": {"seconds": 0}}
            ]
        }),
    );
    let par_node = node(
        "pp",
        "parallel",
        serde_json::json!({
            "branches": [
                {"id": "b1", "node_type": "delay", "config": {"seconds": 0},
                 "depends_on": ["x"], "is_terminal": true}
            ]
        }),
    );
    let w = wf(
        vec![loop_node, par_node],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    let loop_warn = warnings.iter().find(|x| x.contains("lp")).unwrap();
    assert!(
        loop_warn.contains("c1")
            && loop_warn.contains("depends_on")
            && loop_warn.contains("is_terminal"),
        "loop 预警必须点名子节点与死字段: {loop_warn}"
    );
    assert!(
        loop_warn.contains("字段（depends_on/is_terminal）"),
        "死字段清单必须只含 depends_on/is_terminal（retry_count/timeout 已生效）: {loop_warn}"
    );
    let par_warn = warnings.iter().find(|x| x.contains("pp")).unwrap();
    assert!(
        par_warn.contains("b1")
            && par_warn.contains("depends_on")
            && par_warn.contains("is_terminal"),
        "parallel 预警必须点名分支与死字段: {par_warn}"
    );
}

/// BUG-20270101-002 同族（承接 007）：B62 后子节点 timeout 是活配置，
/// 但 007 的 lint 只走顶层 wf.nodes——内联子节点不可解析 timeout 静默
/// 落 None = 单次尝试无超时墙钟，零报错。草稿期点名子节点与原文值。
#[test]
fn l_composite_child_unparsable_timeout_warns() {
    let loop_node = node(
        "lp",
        "loop",
        serde_json::json!({
            "mode": "counter",
            "nodes": [
                {"id": "c1", "node_type": "delay", "config": {"seconds": 0},
                 "timeout": "2m30s"},
                {"id": "c2", "node_type": "delay", "config": {"seconds": 0}}
            ]
        }),
    );
    let par_node = node(
        "pp",
        "parallel",
        serde_json::json!({
            "branches": [
                {"id": "b1", "node_type": "delay", "config": {"seconds": 0},
                 "timeout": "500ms"}
            ]
        }),
    );
    let w = wf(
        vec![loop_node, par_node],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    let loop_warn = warnings.iter().find(|x| x.contains("lp")).unwrap();
    assert!(
        loop_warn.contains("c1") && loop_warn.contains("2m30s") && loop_warn.contains("不限时"),
        "loop 预警必须点名子节点、原文值并说明不限时后果: {loop_warn}"
    );
    assert!(!loop_warn.contains("c2"), "干净子节点不得误伤: {loop_warn}");
    let par_warn = warnings.iter().find(|x| x.contains("pp")).unwrap();
    assert!(
        par_warn.contains("b1") && par_warn.contains("500ms"),
        "parallel 预警必须点名分支与原文值: {par_warn}"
    );
}

#[test]
fn l_composite_child_nonstring_shapes_warn() {
    // BUG-20270101-005：子节点 timeout 非字符串 / retry_count 非数字——
    // 消费侧（get_config_node_list 的 as_str / as_u64）静默落 None
    // （timeout=不限时、retry_count=0 重试），顶层同形态是 parse 响亮报错
    // （NodeDef 严格 typed）；lint 必须补信号，且不得误伤合法形态子节点。
    let loop_node = node(
        "lp",
        "loop",
        serde_json::json!({
            "mode": "counter",
            "nodes": [
                {"id": "c1", "node_type": "delay", "config": {"seconds": 0},
                 "timeout": 90, "retry_count": "3"},
                {"id": "c2", "node_type": "delay", "config": {"seconds": 0},
                 "timeout": "30s", "retry_count": 2},
                {"id": "c3", "node_type": "delay", "config": {"seconds": 0},
                 "timeout": null, "retry_count": null}
            ]
        }),
    );
    let w = wf(
        vec![loop_node],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    let warnings = lint(&w);
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    let t_warn = warnings
        .iter()
        .find(|x| x.contains("非字符串形态"))
        .expect("timeout 非字符串形态预警缺失");
    assert!(
        t_warn.contains("lp") && t_warn.contains("c1") && t_warn.contains("90"),
        "timeout 形态预警必须点名复合节点/子节点/原文值: {t_warn}"
    );
    assert!(
        !t_warn.contains("c2"),
        "合法字符串 timeout 子节点不得误伤: {t_warn}"
    );
    assert!(
        !t_warn.contains("c3"),
        "null timeout（显式置空，顶层合法 None）不得误伤: {t_warn}"
    );
    let r_warn = warnings
        .iter()
        .find(|x| x.contains("非数字形态"))
        .expect("retry_count 非数字形态预警缺失");
    assert!(
        r_warn.contains("c1") && r_warn.contains("\"3\""),
        "retry_count 形态预警必须点名子节点与原文值: {r_warn}"
    );
    assert!(
        !r_warn.contains("c3"),
        "null retry_count（缺失默认等价）不得误伤: {r_warn}"
    );
}

#[test]
fn l_composite_child_clean_and_toplevel_fields_no_warning() {
    // 干净子节点（只有 id/node_type/config）零预警；顶层复合节点自身带
    // retry_count/timeout 是 scheduler 生效的合法配置，不得误伤（反向锚）。
    let mut lp = node(
        "lp",
        "loop",
        serde_json::json!({
            "mode": "counter",
            "nodes": [{"id": "c1", "node_type": "delay", "config": {"seconds": 0}}]
        }),
    );
    lp.retry_count = 2;
    lp.timeout = Some("30s".into());
    let par_node = node(
        "pp",
        "parallel",
        serde_json::json!({
            "nodes": [{"id": "b1", "node_type": "delay", "config": {"seconds": 0}}]
        }),
    );
    let w = wf(
        vec![lp, par_node],
        vec![TriggerConfig {
            trigger_type: "cron".into(),
            config: HashMap::new(),
        }],
    );
    assert!(lint(&w).is_empty(), "{:?}", lint(&w));
}
