//! BUG-20261202-024 回归：one-shot discovery 的失败必须与「真零能力」可区分。
//!
//! 旧行为：握手成功后三个 list 查询失败被静默塌缩成空列表（tracing WARN
//! 只进日志流）——「服务器握手 OK 但所有能力查询超时/报错」与「服务器真
//! 的没有能力」在 DiscoveryResult、CLI 退出码、agent 文本三层全部不可区分，
//! agent 会把能力残缺的服务器误判为无能力服务器并静默挂零工具。
//!
//! 修复后契约：失败逐条记录进 `DiscoveryResult.failed_lists`（list 名 +
//! 错误文本）；全部成功时该字段为空。真零能力服务器 = 列表为空 **且**
//! failed_lists 为空——两者就此可分。
//!
//! 测试形态：python 假 MCP server（行分隔 JSON-RPC over stdio，与本仓库
//! 实机对抗验证同形）。依赖外部 python → 按仓库纪律先 trivial 探针，
//! 环境不满足诚实 SKIP 并注明原因。失败形态用 JSON-RPC error 响应
//! （client 立即 Err，不赌超时墙钟，测试秒级确定性）。

use nemesis_mcp::manager::discover_server_metadata;

/// 假 MCP server：initialize 正常应答；list 请求按模式应答。
///   fail      — 三个 list 一律回 JSON-RPC error（立即失败，不耗超时）
///   failtools — 仅 tools/list 回 error，resources/prompts 回合法空列表
///   empty     — 三个 list 一律回合法空列表（真零能力服务器）
const FAKE_SERVER: &str = r#"
import sys, json

MODE = sys.argv[1]

def send(o):
    sys.stdout.write(json.dumps(o) + "\n")
    sys.stdout.flush()

def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    try:
        return json.loads(line)
    except Exception:
        return {}

req = read()
send({"jsonrpc": "2.0", "id": req.get("id"), "result": {
    "protocolVersion": "2025-06-18",
    "capabilities": {"tools": {}},
    "serverInfo": {"name": "fake-discovery", "version": "1.0.0"}}})

while True:
    r = read()
    m = r.get("method", "")
    if m == "notifications/initialized":
        continue
    rid = r.get("id")
    if MODE == "fail" or (MODE == "failtools" and m == "tools/list"):
        send({"jsonrpc": "2.0", "id": rid,
              "error": {"code": -32601, "message": "list refused by fake server"}})
        continue
    if m == "tools/list":
        send({"jsonrpc": "2.0", "id": rid, "result": {"tools": []}})
    elif m == "resources/list":
        send({"jsonrpc": "2.0", "id": rid, "result": {"resources": []}})
    elif m == "prompts/list":
        send({"jsonrpc": "2.0", "id": rid, "result": {"prompts": []}})
"#;

/// trivial 探针找 python（仓库纪律：依赖外部工具先实跑探测，缺席诚实 SKIP）。
fn python_command() -> Option<String> {
    for cand in ["python", "python3"] {
        let ok = std::process::Command::new(cand)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return Some(cand.to_string());
        }
    }
    None
}

fn write_fake_script(dir: &std::path::Path) -> String {
    let script = dir.join("fake_discovery_server.py");
    std::fs::write(&script, FAKE_SERVER).unwrap();
    script.display().to_string()
}

fn names(result: &nemesis_mcp::manager::DiscoveryResult) -> Vec<&'static str> {
    result.failed_lists.iter().map(|(n, _)| *n).collect()
}

#[tokio::test]
async fn all_failed_lists_are_recorded_not_collapsed() {
    let Some(py) = python_command() else {
        eprintln!(
            "SKIP: python/python3 不在 PATH —— one-shot discovery 失败记录回归需要假 MCP server 进程"
        );
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let script = write_fake_script(dir.path());

    let result = discover_server_metadata(&py, vec![script, "fail".into()], vec![], 5, None)
        .await
        .expect("握手成功：查询全败时 discovery 仍应 Ok（失败走 failed_lists 记录）");

    assert!(result.tools.is_empty());
    assert!(result.resources.is_empty());
    assert!(result.prompts.is_empty());
    assert_eq!(
        names(&result),
        ["tools", "resources", "prompts"],
        "三个查询全败必须逐条记录，不得静默塌缩成空列表"
    );
    for (n, e) in &result.failed_lists {
        assert!(
            !e.is_empty(),
            "failed_lists[{n}] 的错误文本不得为空（agent 文本面要能展示根因）"
        );
    }
}

#[tokio::test]
async fn genuine_empty_server_has_empty_failed_lists() {
    let Some(py) = python_command() else {
        eprintln!(
            "SKIP: python/python3 不在 PATH —— one-shot discovery 失败记录回归需要假 MCP server 进程"
        );
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let script = write_fake_script(dir.path());

    let result = discover_server_metadata(&py, vec![script, "empty".into()], vec![], 5, None)
        .await
        .expect("合法零能力服务器 discovery 应 Ok");

    assert!(result.tools.is_empty());
    assert!(result.resources.is_empty());
    assert!(result.prompts.is_empty());
    assert!(
        result.failed_lists.is_empty(),
        "真零能力服务器 failed_lists 必须为空——这正是与「查询全败」可区分的关键"
    );
}

#[tokio::test]
async fn partial_failure_records_only_the_failed_query() {
    let Some(py) = python_command() else {
        eprintln!(
            "SKIP: python/python3 不在 PATH —— one-shot discovery 失败记录回归需要假 MCP server 进程"
        );
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let script = write_fake_script(dir.path());

    let result = discover_server_metadata(&py, vec![script, "failtools".into()], vec![], 5, None)
        .await
        .expect("部分失败 discovery 仍应 Ok");

    assert_eq!(
        names(&result),
        ["tools"],
        "部分失败只记录失败的那一条——成功的 resources/prompts 保持空列表但不进 failed_lists"
    );
    assert!(result.resources.is_empty());
    assert!(result.prompts.is_empty());
}
