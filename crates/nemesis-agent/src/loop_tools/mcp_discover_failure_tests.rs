//! BUG-20261202-024：discovery 失败面渲染——agent 文本层不得把「查询失败
//! 导致的空」误读为「无能力服务器」。manager 侧把失败记录进
//! `DiscoveryResult.failed_lists`（不再静默塌缩），本文件钉住渲染契约：
//! 有失败 → 失败节先行；零失败 → 无失败节。

use super::mcp::format_discovery_result;
use nemesis_mcp::manager::DiscoveryResult;

fn bare_result(failed: Vec<(&'static str, String)>) -> DiscoveryResult {
    DiscoveryResult {
        server_info: None,
        tools: Vec::new(),
        resources: Vec::new(),
        prompts: Vec::new(),
        failed_lists: failed,
    }
}

#[test]
fn failed_queries_render_before_capability_sections() {
    let out = format_discovery_result(&bare_result(vec![
        ("tools", "transport error -3: request timed out".to_string()),
        ("resources", "connection closed".to_string()),
        ("prompts", "connection closed".to_string()),
    ]));

    assert!(
        out.contains("### Failed Queries"),
        "有失败必须渲染失败节：{out}"
    );
    let fq = out.find("### Failed Queries").unwrap();
    let tools = out.find("### Tools").unwrap();
    assert!(fq < tools, "失败节必须先于能力节（先读失败再读结果）");
    assert!(
        out.contains("request timed out"),
        "错误文本必须原样渲染（根因可回查）"
    );
    assert!(out.contains("- **tools**:"), "失败 list 名必须渲染");
}

#[test]
fn partial_failure_only_lists_failed_entries() {
    let out = format_discovery_result(&bare_result(vec![("tools", "list refused".to_string())]));

    assert!(out.contains("### Failed Queries"));
    assert!(out.contains("- **tools**: list refused"));
    assert!(
        !out.contains("- **resources**:"),
        "未失败的查询不得进失败节"
    );
    assert!(!out.contains("- **prompts**:"));
}

#[test]
fn clean_discovery_has_no_failure_section() {
    let out = format_discovery_result(&bare_result(Vec::new()));
    assert!(
        !out.contains("Failed Queries"),
        "零失败不得渲染失败节（真零能力服务器照常展示）"
    );
    assert!(out.contains("### Tools"));
}
