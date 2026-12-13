//! 工具 schema↔impl 契约一致性回归（BUG-20261211-021，R4617 工具 args
//! schema 对账横扫）。钉三类已裁决形态：
//! 1. 死参不声明——spawn `context`（全仓零消费）、cluster_rpc `timeout`
//!    （实现只认 channel 级配置超时，args 形态从未接线）已摘，不得回潮；
//! 2. 实现消费面参数必须声明——install_skill `registry`/`version`/`force`
//!    （execute 读 val 三键，schema 原本只声明 name = 按 schema 调用永不可
//!    达的能力）已补齐；
//! 3. cron 的 `schedule`=回退、`deliver`=store 往返豁免另有既有裁决
//!    （mod.rs 注 + cron_tool_tests），不在本文件重复钉。

use super::*;

fn props(v: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = v["properties"]
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

#[test]
fn spawn_schema_has_no_dead_context_param() {
    let tool = SpawnTool::new(SpawnConfig {
        default_model: "test-model".to_string(),
        max_concurrent: 1,
        max_depth: 1,
    });
    let keys = props(&tool.parameters());
    assert!(
        !keys.iter().any(|k| k == "context"),
        "spawn schema 死参 context 必须保持摘除（全仓零消费面）：{keys:?}"
    );
    assert!(
        keys.contains(&"inherit_context".to_string()),
        "inherit_context（dispatch 层消费）必须保持声明：{keys:?}"
    );
    assert!(keys.contains(&"task".to_string()));
}

/// BUG-20261214-006 契约钉：spawn schema 不得 required task（挡死
/// advertised 的 {"action":"list"} 免 task 探询流）+ operation_override
/// 按 action 分档的投影面（list/run 空 task → internal 免审批；
/// run 带真 task → None 落静态表 ProcessSpawn，spawn 副作用审批面不变）。
#[test]
fn spawn_list_flow_reachable_and_override_pins() {
    let tool = SpawnTool::new(SpawnConfig {
        default_model: "test-model".to_string(),
        max_concurrent: 1,
        max_depth: 1,
    });
    let schema = tool.parameters();
    let required = schema["required"].as_array();
    assert!(
        required.map(|r| r.is_empty()).unwrap_or(true),
        "spawn schema 不得再 required task（挡死 list 免 task 流）：{required:?}"
    );
    let ov = |args: &str| tool.operation_override(args).map(|o| o.op_type);
    assert_eq!(ov(r#"{"action":"list"}"#).as_deref(), Some("internal"));
    assert_eq!(ov(r#"{"action":"run"}"#).as_deref(), Some("internal"));
    assert_eq!(ov(r#"{"task":"   "}"#).as_deref(), Some("internal"));
    assert_eq!(ov(r#"{"action":"run","task":"修 bug"}"#), None);
    assert_eq!(ov(r#"{"task":"analyze data"}"#), None);
    assert_eq!(ov("not json"), None);
    assert_eq!(ov(r#"{"action":"bogus","task":"x"}"#), None);
}

#[test]
fn cluster_rpc_schema_has_no_dead_timeout_param() {
    let tool = ClusterRpcTool::new(ClusterRpcConfig::default());
    let keys = props(&tool.parameters());
    assert!(
        !keys.iter().any(|k| k == "timeout"),
        "cluster_rpc schema 死参 timeout 必须保持摘除（per-call 超时从未接线，超时归 channel 级配置）：{keys:?}"
    );
    assert!(keys.contains(&"target".to_string()));
    assert!(keys.contains(&"message".to_string()));
}

#[test]
fn install_skill_schema_declares_all_consumed_params() {
    let manager = nemesis_skills::registry::RegistryManager::new_empty();
    let tool = InstallSkillTool::new(std::sync::Arc::new(manager), "ws".to_string(), None);
    let keys = props(&tool.parameters());
    for k in ["name", "registry", "version", "force"] {
        assert!(
            keys.iter().any(|k2| k2 == k),
            "install_skill schema 必须声明实现消费的 {k}（漏斗测试实测走 {k} 入参）：{keys:?}"
        );
    }
}
