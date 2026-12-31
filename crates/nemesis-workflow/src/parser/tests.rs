use super::*;
use crate::types::{Edge, NodeDef, TriggerConfig};
use std::collections::HashMap;
use std::path::PathBuf;

fn make_workflow(name: &str, nodes: Vec<NodeDef>) -> Workflow {
    Workflow {
        name: name.to_string(),
        description: String::new(),
        version: "1.0.0".to_string(),
        triggers: vec![],
        nodes,
        edges: vec![],
        variables: HashMap::new(),
        metadata: HashMap::new(),
    }
}

fn make_node(id: &str, node_type: &str) -> NodeDef {
    NodeDef {
        id: id.to_string(),
        node_type: node_type.to_string(),
        config: HashMap::new(),
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }
}

#[test]
fn test_parse_json_workflow() {
    let json = r#"{
            "name": "test_wf",
            "description": "A test workflow",
            "version": "1.0.0",
            "nodes": [
                {"id": "n1", "node_type": "llm", "config": {}, "depends_on": [], "retry_count": 0}
            ],
            "edges": [],
            "triggers": [],
            "variables": {}
        }"#;

    let wf = parse_json(json.as_bytes()).unwrap();
    assert_eq!(wf.name, "test_wf");
    assert_eq!(wf.nodes.len(), 1);
    assert_eq!(wf.nodes[0].id, "n1");
}

#[test]
fn test_parse_invalid_json() {
    let json = r#"{"invalid": json}"#;
    let result = parse_json(json.as_bytes());
    assert!(result.is_err());
}

#[test]
fn test_validate_valid_workflow() {
    let wf = make_workflow("test", vec![make_node("n1", "llm")]);
    assert!(validate(&wf).is_ok());
}

#[test]
fn test_validate_no_name() {
    let wf = make_workflow("", vec![make_node("n1", "llm")]);
    let result = validate(&wf);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("name"));
}

#[test]
fn test_validate_no_nodes() {
    let wf = make_workflow("test", vec![]);
    let result = validate(&wf);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("at least one node"));
}

/// BUG-20261123-031 回归锁：retry_count 无上限 = 裸 CLI run 退避自旋近似
/// 永久挂起 + 副作用无限重放。上限 100（loop 节点 safety_cap 同族），
/// 100 恰好在界内放行。
#[test]
fn test_validate_retry_count_capped() {
    let mut wf = make_workflow("test", vec![make_node("n1", "llm"), make_node("n2", "llm")]);
    // 恰在界内：放行
    wf.nodes[0].retry_count = 100;
    assert!(validate(&wf).is_ok());
    // 超界：拒绝，错误串点名节点与上限
    wf.nodes[1].retry_count = 101;
    let result = validate(&wf);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("n2"), "错误串应点名超界节点，实际: {err}");
    assert!(err.contains("100"), "错误串应带上限值，实际: {err}");
}

/// BUG-20270101-002 回归锁：031 的 retry_count 上限闸只走顶层 wf.nodes，
/// parallel/loop 内联子节点的 retry_count 由 get_config_node_list 解析
///（nodes/mod.rs）、被 B62 共用函数原样消费（scheduler.rs）——巨值注册
/// 成功，裸 CLI run 退避自旋近似永久挂起 + 副作用重放。装载闸必须与
/// 顶层同判，错误带 parent/child 路径标签。
#[test]
fn test_validate_retry_count_capped_in_parallel_child() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "c1", "node_type": "llm",
              "config": { "prompt": "x" }, "retry_count": 101 },
        ]),
    );
    let wf = make_workflow("wf", vec![make_node_with_config("par", "parallel", config)]);
    let result = validate(&wf);
    assert!(result.is_err(), "内联子节点 retry_count 超界必须装载期拒绝");
    let err = result.unwrap_err();
    assert!(
        err.contains("par/c1"),
        "错误须带 parent/child 路径标签，实际: {err}"
    );
    assert!(err.contains("100"), "错误须带上限值，实际: {err}");
}

#[test]
fn test_validate_retry_count_ok_in_composite_child() {
    // 恰在界内（100）放行；键缺失 = 0 放行（get_config_node_list
    // unwrap_or(0) 同源语义）——不能误伤合法配置。
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "c1", "node_type": "llm",
              "config": { "prompt": "x" }, "retry_count": 100 },
            { "id": "c2", "node_type": "delay", "config": { "seconds": 0 } },
        ]),
    );
    let wf = make_workflow("wf", vec![make_node_with_config("lp", "loop", config)]);
    assert!(validate(&wf).is_ok());
}

#[test]
fn test_validate_retry_count_capped_in_nested_composite_child() {
    // 嵌套：loop → parallel（branches 兜底容器）→ 子节点巨值，递归走查
    // 必须命中且路径标签带全链（outer/deep/b0）。
    let inner = serde_json::json!([
        { "id": "deep", "node_type": "parallel",
          "config": { "branches": [ { "id": "b0", "node_type": "llm",
              "config": { "prompt": "x" }, "retry_count": 1000000000000u64 } ] } },
    ]);
    let mut config = HashMap::new();
    config.insert("nodes".to_string(), inner);
    let wf = make_workflow("wf", vec![make_node_with_config("outer", "loop", config)]);
    let err = validate(&wf).unwrap_err();
    assert!(
        err.contains("outer/deep/b0"),
        "错误须带全链 parent/child 路径标签，实际: {err}"
    );
}

#[test]
fn test_validate_duplicate_node_id() {
    let wf = make_workflow(
        "test",
        vec![make_node("n1", "llm"), make_node("n1", "tool")],
    );
    let result = validate(&wf);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("duplicate"));
}

#[test]
fn test_validate_invalid_edge() {
    let mut wf = make_workflow("test", vec![make_node("n1", "llm")]);
    wf.edges.push(Edge {
        from_node: "n1".to_string(),
        to_node: "nonexistent".to_string(),
        condition: None,
    });
    let result = validate(&wf);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown"));
}

#[test]
fn test_validate_invalid_depends_on() {
    let mut wf = make_workflow("test", vec![make_node("n1", "llm")]);
    wf.nodes[0].depends_on = vec!["nonexistent".to_string()];
    let result = validate(&wf);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("depends_on unknown"));
}

#[test]
fn test_validate_unknown_trigger_type() {
    let mut wf = make_workflow("test", vec![make_node("n1", "llm")]);
    wf.triggers.push(TriggerConfig {
        trigger_type: "unknown".to_string(),
        config: HashMap::new(),
    });
    let result = validate(&wf);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown type"));
}

#[test]
fn test_parse_yaml_workflow() {
    let yaml = r#"
name: yaml_test
description: A YAML test workflow
version: "1.0.0"
nodes:
  - id: n1
    node_type: llm
    config: {}
    depends_on: []
    retry_count: 0
edges: []
triggers: []
variables: {}
"#;
    let wf = parse(yaml.as_bytes()).unwrap();
    assert_eq!(wf.name, "yaml_test");
    assert_eq!(wf.nodes.len(), 1);
}

#[test]
fn test_validate_empty_node_id() {
    let wf = make_workflow(
        "test",
        vec![NodeDef {
            id: String::new(),
            node_type: "llm".to_string(),
            config: HashMap::new(),
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        }],
    );
    let result = validate(&wf);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("missing id"));
}

#[test]
fn test_validate_edge_from_unknown_node() {
    let mut wf = make_workflow("test", vec![make_node("n1", "llm")]);
    wf.edges.push(Edge {
        from_node: "nonexistent".to_string(),
        to_node: "n1".to_string(),
        condition: None,
    });
    let result = validate(&wf);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("'from'"));
}

#[test]
fn test_validate_valid_trigger_types() {
    for trigger_type in &["cron", "webhook", "event", "message"] {
        let mut wf = make_workflow("test", vec![make_node("n1", "llm")]);
        let mut cfg = HashMap::new();
        // BUG-20261214-018：cron 触发器要求可解析 schedule——夹具给合法值，
        // 本测试只验类型识别面。
        if *trigger_type == "cron" {
            cfg.insert(
                "schedule".to_string(),
                serde_json::Value::String("0 9 * * *".into()),
            );
        }
        wf.triggers.push(TriggerConfig {
            trigger_type: trigger_type.to_string(),
            config: cfg,
        });
        assert!(
            validate(&wf).is_ok(),
            "Trigger type '{}' should be valid",
            trigger_type
        );
    }
}

#[test]
fn test_validate_multi_node_dag() {
    let wf = Workflow {
        name: "multi_node".to_string(),
        description: String::new(),
        version: "1.0.0".to_string(),
        triggers: vec![],
        nodes: vec![
            make_node("start", "trigger"),
            make_node("process", "llm"),
            make_node("end", "output"),
        ],
        edges: vec![
            Edge {
                from_node: "start".to_string(),
                to_node: "process".to_string(),
                condition: None,
            },
            Edge {
                from_node: "process".to_string(),
                to_node: "end".to_string(),
                condition: None,
            },
        ],
        variables: HashMap::new(),
        metadata: HashMap::new(),
    };
    assert!(validate(&wf).is_ok());
}

#[test]
fn test_parse_json_with_variables() {
    let json = r#"{
            "name": "var_wf",
            "nodes": [{"id": "n1", "node_type": "llm", "config": {}, "depends_on": [], "retry_count": 0}],
            "edges": [],
            "variables": {"input": "hello", "count": "5"}
        }"#;

    let wf = parse_json(json.as_bytes()).unwrap();
    assert_eq!(wf.variables.get("input").unwrap(), "hello");
}

#[test]
fn test_parse_json_with_metadata() {
    let json = r#"{
            "name": "meta_wf",
            "nodes": [{"id": "n1", "node_type": "llm", "config": {}, "depends_on": [], "retry_count": 0}],
            "edges": [],
            "metadata": {"author": "test", "version": "2.0"}
        }"#;

    let wf = parse_json(json.as_bytes()).unwrap();
    assert_eq!(wf.metadata.get("author").unwrap(), "test");
}

#[test]
fn test_parse_yaml_invalid() {
    let yaml = "not: valid: yaml: [";
    let result = parse(yaml.as_bytes());
    assert!(result.is_err());
}

#[test]
fn test_parse_file_nonexistent() {
    let result = parse_file(&PathBuf::from("/nonexistent/workflow.yaml"));
    assert!(result.is_err());
}

#[test]
fn test_parse_file_valid() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("test.json");
    let json = r#"{
            "name": "file_wf",
            "nodes": [{"id": "n1", "node_type": "llm", "config": {}, "depends_on": [], "retry_count": 0}],
            "edges": []
        }"#;
    std::fs::write(&file_path, json).unwrap();

    let wf = parse_file(&file_path).unwrap();
    assert_eq!(wf.name, "file_wf");
}

#[test]
fn test_validate_node_with_depends_on() {
    let mut wf = make_workflow(
        "test",
        vec![
            make_node("n1", "llm"),
            NodeDef {
                id: "n2".to_string(),
                node_type: "tool".to_string(),
                config: HashMap::new(),
                depends_on: vec!["n1".to_string()],
                retry_count: 0,
                timeout: None,
                is_terminal: false,
            },
        ],
    );
    wf.edges.push(Edge {
        from_node: "n1".to_string(),
        to_node: "n2".to_string(),
        condition: None,
    });
    assert!(validate(&wf).is_ok());
}

#[test]
fn test_validate_conditional_edge() {
    let mut wf = make_workflow(
        "test",
        vec![
            make_node("n1", "llm"),
            make_node("n2", "tool"),
            make_node("n3", "output"),
        ],
    );
    wf.edges.push(Edge {
        from_node: "n1".to_string(),
        to_node: "n2".to_string(),
        condition: Some("success".to_string()),
    });
    wf.edges.push(Edge {
        from_node: "n1".to_string(),
        to_node: "n3".to_string(),
        condition: Some("failure".to_string()),
    });
    assert!(validate(&wf).is_ok());
}

#[test]
fn test_parse_json_with_triggers() {
    let json = r#"{
            "name": "triggered_wf",
            "nodes": [{"id": "n1", "node_type": "llm", "config": {}, "depends_on": [], "retry_count": 0}],
            "edges": [],
            "triggers": [
                {"trigger_type": "cron", "config": {"schedule": "0 * * * *"}},
                {"trigger_type": "webhook", "config": {"path": "/api/trigger"}}
            ]
        }"#;

    let wf = parse_json(json.as_bytes()).unwrap();
    assert_eq!(wf.triggers.len(), 2);
    assert_eq!(wf.triggers[0].trigger_type, "cron");
    assert_eq!(wf.triggers[1].trigger_type, "webhook");
}

/// Verify the three developer-facing template files shipped under
/// `nemesisbot/workspace/workflow/definitions/` parse and validate cleanly.
/// Catches schema drift if someone edits the templates without testing
/// them.
#[test]
fn test_shipped_workflow_templates_parse_and_validate() {
    let template_paths = [
        "../../nemesisbot/workspace/workflow/definitions/template-hello-loop.yaml",
        "../../nemesisbot/workspace/workflow/definitions/template-linear-pipeline.yaml",
        "../../nemesisbot/workspace/workflow/definitions/template-parallel-fanout.yaml",
        "../../nemesisbot/workspace/workflow/definitions/template-url-collector-report.yaml",
    ];
    for path_str in template_paths {
        let path = std::path::Path::new(path_str);
        assert!(
            path.exists(),
            "template file missing: {} (run from crate root)",
            path_str
        );
        let wf = parse_file(path).unwrap_or_else(|e| panic!("parse {}: {}", path_str, e));
        validate(&wf).unwrap_or_else(|e| panic!("validate {}: {}", path_str, e));
        assert!(
            !wf.nodes.is_empty(),
            "{} should have at least one node",
            path_str
        );
    }
}

// ---------------------------------------------------------------------------
// BUG-20261214-018 回归锁：装载期上下文无关 authoring 错误（047 同族补齐）
// cron 触发器缺 schedule 键 / cron 表达式不可解析 = 排程层 warn+skip 永不
// 触火（静默）；transform regex_match 坏 pattern = 每跑必炸。三者均可装载
// 期判定，统一在 parser::validate 单点闸拒绝。
// ---------------------------------------------------------------------------

fn cron_trigger(config: &[(&str, serde_json::Value)]) -> TriggerConfig {
    TriggerConfig {
        trigger_type: "cron".to_string(),
        config: config
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect(),
    }
}

#[test]
fn test_validate_rejects_cron_trigger_missing_schedule() {
    let mut wf = make_workflow("t", vec![make_node("a", "script")]);
    wf.triggers.push(cron_trigger(&[]));
    let err = validate(&wf).unwrap_err();
    assert!(
        err.contains("missing 'schedule'"),
        "unexpected error: {err}"
    );
}

#[test]
fn test_validate_rejects_cron_trigger_bad_expression() {
    let mut wf = make_workflow("t", vec![make_node("a", "script")]);
    wf.triggers.push(cron_trigger(&[(
        "schedule",
        serde_json::Value::String("not a cron at all!!!".into()),
    )]));
    let err = validate(&wf).unwrap_err();
    assert!(err.contains("invalid schedule"), "unexpected error: {err}");
}

#[test]
fn test_validate_accepts_cron_trigger_legacy_expression_alias() {
    // BUG-20261114-042 契约保持：legacy `expression` 别名仍合法。
    let mut wf = make_workflow("t", vec![make_node("a", "script")]);
    wf.triggers.push(cron_trigger(&[(
        "expression",
        serde_json::Value::String("0 9 * * *".into()),
    )]));
    assert!(validate(&wf).is_ok());
}

#[test]
fn test_validate_accepts_cron_trigger_valid_schedule() {
    let mut wf = make_workflow("t", vec![make_node("a", "script")]);
    wf.triggers.push(cron_trigger(&[(
        "schedule",
        serde_json::Value::String("0 9 * * *".into()),
    )]));
    assert!(validate(&wf).is_ok());
}

#[test]
fn test_validate_rejects_regex_match_bad_pattern() {
    let mut wf = make_workflow("t", vec![make_node("a", "script")]);
    let mut cfg = HashMap::new();
    cfg.insert(
        "expression".to_string(),
        serde_json::Value::String("regex_match".into()),
    );
    cfg.insert(
        "arg".to_string(),
        serde_json::Value::String("[unclosed".into()),
    );
    wf.nodes[0].node_type = "transform".to_string();
    wf.nodes[0].config = cfg;
    let err = validate(&wf).unwrap_err();
    assert!(err.contains("does not compile"), "unexpected error: {err}");
}

#[test]
fn test_validate_accepts_regex_match_good_and_missing_arg() {
    // 合法 pattern 通过；无 arg（空 = 运行期诚实报错形态）不拦——
    // 边界：装载期只拦「上下文无关恒错」，空 arg 语义归运行期。
    let mut wf = make_workflow("t", vec![make_node("a", "script")]);
    let mut cfg = HashMap::new();
    cfg.insert(
        "expression".to_string(),
        serde_json::Value::String("regex_match".into()),
    );
    cfg.insert(
        "arg".to_string(),
        serde_json::Value::String("(\\d+)-(\\w+)".into()),
    );
    wf.nodes[0].node_type = "transform".to_string();
    wf.nodes[0].config = cfg;
    assert!(validate(&wf).is_ok());

    wf.nodes[0].config.remove("arg");
    assert!(validate(&wf).is_ok());
}

// ---------------------------------------------------------------------------
// 回归锁：composite（parallel/loop）内禁止 human_review 子节点
// ---------------------------------------------------------------------------

fn make_node_with_config(
    id: &str,
    node_type: &str,
    config: HashMap<String, serde_json::Value>,
) -> NodeDef {
    NodeDef {
        id: id.to_string(),
        node_type: node_type.to_string(),
        config,
        depends_on: vec![],
        retry_count: 0,
        timeout: None,
        is_terminal: false,
    }
}

#[test]
fn test_validate_rejects_human_review_inside_parallel() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "review", "node_type": "human_review", "config": { "message": "审批" } },
        ]),
    );
    let wf = make_workflow(
        "wf",
        vec![
            make_node_with_config("par", "parallel", config),
            make_node("t", "delay"),
        ],
    );
    let err = validate(&wf).unwrap_err();
    assert!(
        err.contains("human_review"),
        "错误须点名 human_review：{err}"
    );
    assert!(err.contains("par"), "错误须点名 composite 节点 id：{err}");
}

#[test]
fn test_validate_rejects_human_review_inside_loop() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "review", "node_type": "human_review", "config": {} },
        ]),
    );
    let wf = make_workflow("wf", vec![make_node_with_config("lp", "loop", config)]);
    let err = validate(&wf).unwrap_err();
    assert!(
        err.contains("loop") || err.contains("human_review"),
        "{err}"
    );
}

#[test]
fn test_validate_rejects_human_review_nested_composite() {
    // 嵌套：parallel → parallel → human_review，递归走查必须命中。
    let inner = serde_json::json!([
        { "id": "deep", "node_type": "parallel",
          "config": { "nodes": [ { "id": "r2", "node_type": "human_review", "config": {} } ] } },
    ]);
    let mut config = HashMap::new();
    config.insert("nodes".to_string(), inner);
    let wf = make_workflow(
        "wf",
        vec![make_node_with_config("outer", "parallel", config)],
    );
    let err = validate(&wf).unwrap_err();
    assert!(err.contains("human_review"), "{err}");
}

#[test]
fn test_validate_rejects_human_review_legacy_type_key() {
    // get_config_node_list 兼容 legacy `type` 键，走查须同款识别。
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([ { "id": "r", "type": "human_review", "config": {} } ]),
    );
    let wf = make_workflow("wf", vec![make_node_with_config("par", "parallel", config)]);
    assert!(validate(&wf).is_err());
}

#[test]
fn test_validate_allows_plain_children_in_composite() {
    // 非 human_review 子节点照常放行（回归保护：不能一刀切禁 composite 子节点）。
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "a", "node_type": "llm", "config": { "prompt": "x" } },
            { "id": "b", "node_type": "delay", "config": { "seconds": 0 } },
        ]),
    );
    let wf = make_workflow("wf", vec![make_node_with_config("par", "parallel", config)]);
    assert!(validate(&wf).is_ok());
}

#[test]
fn test_validate_allows_top_level_human_review() {
    // 顶层 human_review 是 Waiting 语义的正主，必须照常放行。
    let wf = make_workflow(
        "wf",
        vec![make_node("review", "human_review"), make_node("t", "delay")],
    );
    assert!(validate(&wf).is_ok());
}

// BUG-20261110-044 同族接线回归锁：serde_yaml 深嵌套栈溢出闸 ------------

#[test]
fn test_parse_rejects_yaml_nesting_bomb() {
    // serde_yaml 0.9 递归下降对深嵌套栈溢出（abort 不可捕获）——词法闸
    // 必须在喂 serde_yaml 之前诚实拒绝。
    let bomb = format!("name: x\ntests: {}", "[".repeat(200));
    let err = parse(bomb.as_bytes()).unwrap_err();
    assert!(err.contains("nesting depth"), "{err}");
}

#[test]
fn test_parse_rejects_bomb_hidden_behind_apostrophe() {
    // 度量件核心修复形态：plain scalar 撇号幻影引号曾跨行吞掉后续行
    // 计深（守卫被绕过）——修复后炸弹必须被拒。
    let bomb = format!("desc: it's\nnodes: {}", "[".repeat(200));
    let err = parse(bomb.as_bytes()).unwrap_err();
    assert!(err.contains("nesting depth"), "{err}");
}

#[test]
fn test_parse_normal_workflow_still_parses() {
    // 合法 workflow（嵌套 ≤3）不误伤。
    let yaml = r#"
name: normal_wf
nodes:
  - id: n1
    node_type: llm
    config:
      prompt: "hello"
    depends_on: []
    retry_count: 0
edges: []
"#;
    let wf = parse(yaml.as_bytes()).unwrap();
    assert_eq!(wf.name, "normal_wf");
}

// ---------------------------------------------------------------------------
// BUG-20261213-047：transform 表达式装载期校验（红→绿）
// ---------------------------------------------------------------------------

/// 未知 transform 表达式必须在装载期点名校验失败——漂移到运行期才会
/// 让出厂模板首跑即败（normalize 实证）。
#[test]
fn test_validate_rejects_unknown_transform_expression() {
    let mut node = make_node("t", "transform");
    node.config.insert(
        "expression".to_string(),
        serde_json::Value::String("normalize".to_string()),
    );
    let wf = make_workflow("wf_bad_expr", vec![node]);
    let err = validate(&wf).unwrap_err();
    assert!(
        err.contains("unknown transform expression") && err.contains("normalize"),
        "装载期必须点名拒绝未知 transform 表达式: {err}"
    );
}

/// 支持集内的表达式照常通过。
#[test]
fn test_validate_accepts_known_transform_expression() {
    let mut node = make_node("t", "transform");
    node.config.insert(
        "expression".to_string(),
        serde_json::Value::String("identity".to_string()),
    );
    let wf = make_workflow("wf_ok_expr", vec![node]);
    assert!(validate(&wf).is_ok());
}

/// expression 缺席 = 缺省 identity 语义，不拒。
#[test]
fn test_validate_allows_missing_transform_expression() {
    let node = make_node("t", "transform");
    let wf = make_workflow("wf_no_expr", vec![node]);
    assert!(validate(&wf).is_ok());
}

/// 非 transform 节点带 expression 键不受本闸约束（其它节点类型的
/// config 契约独立）。
#[test]
fn test_validate_ignores_expression_on_non_transform_nodes() {
    let mut node = make_node("s", "script");
    node.config.insert(
        "expression".to_string(),
        serde_json::Value::String("whatever".to_string()),
    );
    let wf = make_workflow("wf_script_expr", vec![node]);
    assert!(validate(&wf).is_ok());
}

// ---------------------------------------------------------------------------
// BUG-20261219-010：transform 装载闸覆盖 parallel/loop 内联复合子节点
// ---------------------------------------------------------------------------

/// 内联 transform 子节点带未知表达式必须装载期拒绝（旧版只走顶层 wf.nodes，
/// 内联子节点运行期经 execute_inline_node 同样分派 TransformNodeExecutor
/// 却绕闸——首跑才败）。
#[test]
fn test_validate_rejects_unknown_transform_in_parallel_child() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "bad", "node_type": "transform", "config": { "expression": "normalize" } },
        ]),
    );
    let wf = make_workflow(
        "wf_inline_bad_expr",
        vec![make_node_with_config("par", "parallel", config)],
    );
    let err = validate(&wf).unwrap_err();
    assert!(
        err.contains("unknown transform expression") && err.contains("normalize"),
        "内联子节点未知表达式须装载期拒绝: {err}"
    );
    assert!(
        err.contains("par/bad"),
        "错误须带 parent/child 路径标签: {err}"
    );
}

/// loop 的 branches 数组同闸：坏 regex_match pattern 装载期拒绝。
#[test]
fn test_validate_rejects_bad_regex_in_loop_branch_child() {
    let mut config = HashMap::new();
    config.insert(
        "branches".to_string(),
        serde_json::json!([
            { "id": "t1", "node_type": "transform",
              "config": { "expression": "regex_match", "arg": "([bad" } },
        ]),
    );
    let wf = make_workflow(
        "wf_inline_bad_regex",
        vec![make_node_with_config("lp", "loop", config)],
    );
    let err = validate(&wf).unwrap_err();
    assert!(
        err.contains("does not compile"),
        "内联子节点坏 pattern 须装载期拒绝: {err}"
    );
    assert!(
        err.contains("lp/t1"),
        "错误须带 parent/child 路径标签: {err}"
    );
}

/// 嵌套复合（parallel → loop → transform）递归走查命中，路径标签逐级累积。
#[test]
fn test_validate_rejects_bad_transform_in_nested_composite() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            {
                "id": "inner",
                "node_type": "loop",
                "config": {
                    "nodes": [
                        { "id": "leaf", "node_type": "transform",
                          "config": { "expression": "nope" } },
                    ],
                },
            },
        ]),
    );
    let wf = make_workflow(
        "wf_nested_composite",
        vec![make_node_with_config("outer", "parallel", config)],
    );
    let err = validate(&wf).unwrap_err();
    assert!(
        err.contains("unknown transform expression"),
        "嵌套复合子节点须装载期拒绝: {err}"
    );
    assert!(
        err.contains("outer/inner/leaf"),
        "路径标签须逐级累积: {err}"
    );
}

/// legacy `type` 键的 inline 子节点同款识别（与 get_config_node_list 对齐）。
#[test]
fn test_validate_rejects_bad_transform_child_with_legacy_type_key() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "t", "type": "transform", "config": { "expression": "normalize" } },
        ]),
    );
    let wf = make_workflow(
        "wf_legacy_key",
        vec![make_node_with_config("lp", "loop", config)],
    );
    let err = validate(&wf).unwrap_err();
    assert!(
        err.contains("unknown transform expression"),
        "legacy type 键须同款识别: {err}"
    );
}

/// 契约对称：内联子节点 expression 缺席照旧放行（缺省 identity 语义，
/// 与顶层 test_validate_allows_missing_transform_expression 同判）。
#[test]
fn test_validate_allows_missing_expression_on_inline_transform_child() {
    let mut config = HashMap::new();
    config.insert(
        "nodes".to_string(),
        serde_json::json!([
            { "id": "t", "node_type": "transform", "config": {} },
        ]),
    );
    let wf = make_workflow(
        "wf_inline_missing_ok",
        vec![make_node_with_config("par", "parallel", config)],
    );
    assert!(validate(&wf).is_ok());
}

/// 非 transform 的内联子节点带 expression 键不受本闸约束。
#[test]
fn test_validate_ignores_expression_on_inline_non_transform_children() {
    let mut config = HashMap::new();
    config.insert(
        "branches".to_string(),
        serde_json::json!([
            { "id": "s", "node_type": "script", "config": { "expression": "whatever" } },
        ]),
    );
    let wf = make_workflow(
        "wf_inline_non_transform",
        vec![make_node_with_config("par", "parallel", config)],
    );
    assert!(validate(&wf).is_ok());
}
