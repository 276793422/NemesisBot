//! MCP handler 补测（覆盖率，2026-08-25）。
//!
//! 既有 `handlers/tests.rs` 已盖 server.add/delete、config.get/save、
//! unknown cmd。这里补两块显示/更新语义：
//! ① `servers` 列表的 legacy 归一化显示（transport_type 空 → "stdio"、
//!    url 空 → 显示 command）——`McpServerConfig::normalize` 只在 add 时跑，
//!    手写的存量配置文件里可以没有这两个字段，展示层必须兜底；
//! ② `server.update` 的全部可选字段 patch 臂（transport_type/description/
//!    headers/provider_name/provider_url/tags——旧清单只盖了 url/args/env/
//!    timeout）。

use super::McpHandler;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
    let ws = dir.path().to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

/// 手写一份存量形态的 config.mcp.json（transport_type/url 缺省）。
fn seed_mcp_config(dir: &tempfile::TempDir, servers: serde_json::Value) {
    let cfg_dir = dir.path().join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.mcp.json"),
        serde_json::json!({ "enabled": true, "servers": servers }).to_string(),
    )
    .unwrap();
}

/// BUG-20261120-027 回归锁：`config.save` 收 `[]` 曾走 serde visit_seq 零
/// 元素臂 = 全默认 McpConfig，整份 MCP 配置被静默重置还回 saved:true。
#[tokio::test]
async fn mcp_config_save_array_payload_loud_rejected_and_disk_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    seed_mcp_config(
        &dir,
        serde_json::json!([{ "name": "keep-me", "command": "svc" }]),
    );
    let h = McpHandler::new();

    let err = h
        .handle_cmd("config.save", Some(serde_json::json!([])), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("must be a JSON object"), "{err}");
    assert!(err.contains("array"), "{err}");

    // 盘上存量 server 原样保留。
    let on_disk: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(on_disk["servers"][0]["name"], "keep-me");
}

#[tokio::test]
async fn servers_display_normalizes_legacy_entries() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    // 存量配置：只有 command，transport_type/url 全空。
    seed_mcp_config(
        &dir,
        serde_json::json!([{ "name": "legacy", "command": "run-server.sh" }]),
    );

    let h = McpHandler::new();
    let out = h.handle_cmd("servers", None, &ctx).await.unwrap().unwrap();
    let servers = out["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 1);
    // 展示层兜底：空 transport_type 显示 "stdio"，空 url 显示 command。
    assert_eq!(servers[0]["transport_type"], "stdio");
    assert_eq!(servers[0]["url"], "run-server.sh");
}

#[tokio::test]
async fn server_update_patches_all_optional_fields_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    seed_mcp_config(
        &dir,
        serde_json::json!([{ "name": "s1", "url": "http://old" }]),
    );

    let h = McpHandler::new();
    let out = h
        .handle_cmd(
            "server.update",
            Some(serde_json::json!({
                "name": "s1",
                "transport_type": "http",
                "description": "patched desc",
                "headers": ["Authorization: b"],
                "provider_name": "prov",
                "provider_url": "https://prov.example",
                "tags": ["a", "b"],
            })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["updated"], true);

    // 落盘回读（config.get）验证全部字段持久化。headers 是敏感键：
    // config.get 回显为脱敏形态（凭据回显脱敏批次），原始值只落盘不回显。
    let cfg = h
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let s = &cfg["servers"][0];
    assert_eq!(s["transport_type"], "http");
    assert_eq!(s["url"], "http://old", "未 patch 的字段必须保持原值");
    assert_eq!(s["description"], "patched desc");
    assert_eq!(
        s["headers"],
        serde_json::json!(["Authorization: ****"]),
        "config.get 回显必须脱敏"
    );
    assert_eq!(s["provider_name"], "prov");
    assert_eq!(s["provider_url"], "https://prov.example");
    assert_eq!(s["tags"], serde_json::json!(["a", "b"]));

    // 回程：UI 把脱敏形态原样存回 → server.update 按键还原存量原值，
    // 落盘仍是完整原值（绝不能把掩码当真值写进配置）。
    h.handle_cmd(
        "server.update",
        Some(serde_json::json!({
            "name": "s1",
            "headers": ["Authorization: ****"],
        })),
        &ctx,
    )
    .await
    .unwrap()
    .unwrap();
    let raw = std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap();
    assert!(
        raw.contains("Authorization: b"),
        "掩码回存必须还原为存量原值: {raw}"
    );
}

// 事务入口并发回归钉（横扫四期）：config.mcp.json 此前四个写臂
// 全部裸 RMW（横扫清单漏网），现收敛到 update_mcp_config（锁在入口内）。
// 两线程并发改不同 server，两个变更都必须存活。

#[test]
fn mcp_update_entries_serialized_both_mutations_survive() {
    let dir = tempfile::tempdir().unwrap();
    seed_mcp_config(
        &dir,
        serde_json::json!([
            { "name": "a", "transport_type": "stdio" },
            { "name": "b", "transport_type": "stdio" }
        ]),
    );
    let ws = dir.path().to_string_lossy().to_string();

    let ws_a = ws.clone();
    let ws_b = ws.clone();
    std::thread::scope(|s| {
        let ra = s.spawn(move || {
            super::update_mcp_config(&ws_a, |cfg| {
                cfg.servers.iter_mut().find(|s| s.name == "a").unwrap().url = "http://a".into();
                Ok(())
            })
        });
        let rb = s.spawn(move || {
            super::update_mcp_config(&ws_b, |cfg| {
                cfg.servers.iter_mut().find(|s| s.name == "b").unwrap().url = "http://b".into();
                Ok(())
            })
        });
        ra.join().unwrap().expect("tx a ok");
        rb.join().unwrap().expect("tx b ok");
    });

    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    let servers = raw["servers"].as_array().unwrap();
    let a = servers.iter().find(|s| s["name"] == "a").unwrap();
    let b = servers.iter().find(|s| s["name"] == "b").unwrap();
    assert_eq!(a["url"], "http://a", "并发事务 a 的变更存活");
    assert_eq!(b["url"], "http://b", "并发事务 b 的变更存活");
}

// abort 语义钉：闭包 Err ⇒ 不落盘（与 config 家族入口同语义）。
#[test]
fn mcp_update_entry_closure_err_leaves_disk_untouched() {
    let dir = tempfile::tempdir().unwrap();
    seed_mcp_config(
        &dir,
        serde_json::json!([{ "name": "a", "transport_type": "stdio", "url": "" }]),
    );
    let ws = dir.path().to_string_lossy().to_string();

    let err = super::update_mcp_config(&ws, |cfg| {
        cfg.servers[0].url = "http://should-not-persist".into();
        Err::<(), String>("deliberate abort".to_string())
    })
    .unwrap_err();
    assert_eq!(err, "deliberate abort");

    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(raw["servers"][0]["url"], "", "abort 后盘上保持事务前状态");
}

// transport_type 入参值集闸——runtime 不支持的值（如
// "sse"）此前 server.add/server.update 原样落盘，挂载时才由分派真相源
// 拒绝。API 输入面收紧为 loud 拒绝，语义与 CLI `mcp add` 同源。
// 值集闸升级为归一闸——大小写变体（"HTTP"）此前原样
// 落盘，而分派真相源别名匹配大小写敏感，挂载期同样 loud 拒绝。现在规范
// 小写落盘（CLI `mcp add` 写盘同款语义）。

#[test]
fn r9_canonical_transport_type_value_set() {
    use super::canonical_transport_type;
    // 合法值返回规范小写形态
    assert_eq!(canonical_transport_type("http").unwrap(), "http");
    assert_eq!(canonical_transport_type("stdio").unwrap(), "stdio");
    // 大小写变体归一（与 CLI build 同源匹配、规范落盘）
    assert_eq!(canonical_transport_type("HTTP").unwrap(), "http");
    assert_eq!(canonical_transport_type("Stdio").unwrap(), "stdio");
    // 未知值 loud 拒绝，错误信息保留用户原值
    for bad in ["sse", "SSE", "websocket", ""] {
        let err = canonical_transport_type(bad).unwrap_err();
        assert!(err.contains("不支持的 transport_type"), "actual: {err}");
        assert!(err.contains(bad), "错误信息应含用户原值 '{bad}': {err}");
    }
}

#[tokio::test]
async fn r9_server_add_rejects_unsupported_transport_without_disk_write() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    let cfg = nemesis_config::McpConfig::default();
    std::fs::write(
        dir.path().join("config/config.mcp.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "name": "sse-srv", "transport_type": "sse", "url": "http://x/sse"
    });
    let err = match handler.handle_cmd("server.add", Some(data), &ctx).await {
        Ok(v) => panic!("sse add must be loudly rejected, got: {v:?}"),
        Err(e) => e,
    };
    assert!(err.contains("不支持的 transport_type"), "actual: {err}");

    // 拒绝后盘上无残留条目
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    assert!(
        raw["servers"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(true),
        "rejected entry must not persist: {raw}"
    );
}

// 大小写变体规范小写落盘——分派真相源别名匹配大小写
// 敏感，"HTTP" 原样落盘会在挂载期被 loud 拒绝（API 接受 runtime 消费不
// 了的值，失败延迟到挂载）。server.add 与 server.update 两臂都归一。
#[tokio::test]
async fn r10_transport_type_case_variants_canonicalized_on_disk() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.mcp.json"),
        serde_json::to_string_pretty(&nemesis_config::McpConfig::default()).unwrap(),
    )
    .unwrap();
    let ctx = make_ctx(&dir);

    // server.add "HTTP" → 盘上 "http"
    let add = serde_json::json!({
        "name": "case-srv", "transport_type": "HTTP", "url": "http://x/mcp"
    });
    handler
        .handle_cmd("server.add", Some(add), &ctx)
        .await
        .expect("HTTP variant must be accepted and canonicalized");

    // server.update 补一个 stdio 条目再改 "Stdio" → 盘上 "stdio"
    let add2 = serde_json::json!({
        "name": "case-stdio", "transport_type": "http", "url": "http://y/mcp"
    });
    handler
        .handle_cmd("server.add", Some(add2), &ctx)
        .await
        .expect("canonical http add must succeed");
    let upd = serde_json::json!({ "name": "case-stdio", "transport_type": "Stdio" });
    handler
        .handle_cmd("server.update", Some(upd), &ctx)
        .await
        .expect("Stdio variant must be accepted and canonicalized");

    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    let servers = raw["servers"].as_array().expect("servers array");
    let get_type = |name: &str| {
        servers
            .iter()
            .find(|s| s["name"] == name)
            .map(|s| s["transport_type"].as_str().unwrap_or("?"))
            .unwrap_or("missing")
    };
    assert_eq!(get_type("case-srv"), "http", "HTTP → http 盘上归一");
    assert_eq!(get_type("case-stdio"), "stdio", "Stdio → stdio 盘上归一");
}

// 头行语法闸——server.add / server.update 写入面与 CLI
// `mcp add` 同源（统一定义 nemesis_config::validate_mcp_header_line）。
// 此前 Dashboard 放行运行期必跳过/必失败的行（缺冒号、保留头、引用名带
// 空格），失败延迟到挂载期 401 且 WARN 对用户不可见。

fn r12_bad_header_lines() -> Vec<&'static str> {
    vec![
        "Authorization",          // 缺冒号
        "Mcp-Session-Id: forged", // 协议保留头
        "X-Key: vault: name",     // 引用名带首尾空格
        "X-Key: vault:",          // 引用名为空
    ]
}

#[tokio::test]
async fn r12_server_add_rejects_illegal_header_line_without_disk_write() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.mcp.json"),
        serde_json::to_string_pretty(&nemesis_config::McpConfig::default()).unwrap(),
    )
    .unwrap();
    let ctx = make_ctx(&dir);

    for bad in r12_bad_header_lines() {
        let data = serde_json::json!({
            "name": "h-srv", "transport_type": "http", "url": "http://x/mcp",
            "headers": ["X-Ok: 1", bad],
        });
        let err = match handler.handle_cmd("server.add", Some(data), &ctx).await {
            Ok(v) => panic!("bad header '{bad}' must be rejected, got: {v:?}"),
            Err(e) => e,
        };
        assert!(
            err.contains("headers 校验失败"),
            "'{bad}' → wrong error: {err}"
        );
    }

    // 拒绝后盘上无残留条目
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    assert!(
        raw["servers"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(true),
        "rejected entries must not persist: {raw}"
    );
}

#[tokio::test]
async fn r12_server_update_rejects_new_illegal_header_line() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    seed_mcp_config(
        &dir,
        serde_json::json!([{
            "name": "s1", "transport_type": "http", "url": "http://x",
            "headers": ["Authorization: b"],
        }]),
    );
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "name": "s1",
        "headers": ["Authorization: b", "X-Bad: vault: x"],
    });
    let err = match handler.handle_cmd("server.update", Some(data), &ctx).await {
        Ok(v) => panic!("new bad header must be rejected, got: {v:?}"),
        Err(e) => e,
    };
    assert!(err.contains("headers 校验失败"), "actual: {err}");

    // 拒绝后盘上 headers 保持原值（事务 abort 语义）
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        raw["servers"][0]["headers"],
        serde_json::json!(["Authorization: b"]),
        "rejected update must not persist: {raw}"
    );
}

#[tokio::test]
async fn r12_server_update_tolerates_masked_legacy_plus_new_good_line() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    seed_mcp_config(
        &dir,
        serde_json::json!([{
            "name": "s1", "transport_type": "http", "url": "http://x",
            "headers": ["Authorization: b"],
        }]),
    );
    let ctx = make_ctx(&dir);

    // UI 回显形态：掩码行（透传存量）+ 新增合法行——掩码行不进校验面，
    // 更新必须成功且盘上 = 存量原值 + 新行。
    let data = serde_json::json!({
        "name": "s1",
        "headers": ["Authorization: ****", "X-Extra: ok"],
    });
    let out = handler
        .handle_cmd("server.update", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["updated"], true);

    let raw = std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap();
    assert!(
        raw.contains("Authorization: b"),
        "掩码行须还原存量原值: {raw}"
    );
    assert!(raw.contains("X-Extra: ok"), "新合法行须落盘: {raw}");
}

// 结构闸 + command 入参消费化——此前 server_add 硬编码
// command 空串，`{"command":...}` 载荷被静默丢弃产出双空死条目；且
// http 无 url / stdio 双空直接落盘，挂载期才炸。

#[tokio::test]
async fn r13_server_add_consumes_command_payload() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.mcp.json"),
        serde_json::to_string_pretty(&nemesis_config::McpConfig::default()).unwrap(),
    )
    .unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "name": "c1", "command": "node", "args": ["server.js"],
    });
    let out = handler
        .handle_cmd("server.add", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["added"], true);

    // 落盘回读：command 消费 + normalize 抄到 url——运行期 stdio 臂
    // （command 直读）与展示层（url 优先）两侧都拿到命令。
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    let s = &raw["servers"][0];
    assert_eq!(s["command"], "node", "command 入参必须落盘: {raw}");
    assert_eq!(s["url"], "node", "normalize 须把 command 抄到 url: {raw}");
}

#[tokio::test]
async fn r13_server_add_rejects_http_without_url() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.mcp.json"),
        serde_json::to_string_pretty(&nemesis_config::McpConfig::default()).unwrap(),
    )
    .unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "h1", "transport_type": "http" });
    let err = match handler.handle_cmd("server.add", Some(data), &ctx).await {
        Ok(v) => panic!("http without url must be rejected, got: {v:?}"),
        Err(e) => e,
    };
    assert!(err.contains("需要 url"), "actual: {err}");

    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    assert!(
        raw["servers"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(true),
        "rejected entry must not persist: {raw}"
    );
}

#[tokio::test]
async fn r13_server_add_rejects_stdio_without_command() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.mcp.json"),
        serde_json::to_string_pretty(&nemesis_config::McpConfig::default()).unwrap(),
    )
    .unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "s1" });
    let err = match handler.handle_cmd("server.add", Some(data), &ctx).await {
        Ok(v) => panic!("stdio without command must be rejected, got: {v:?}"),
        Err(e) => e,
    };
    assert!(err.contains("启动命令"), "actual: {err}");

    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    assert!(
        raw["servers"]
            .as_array()
            .map(|a| a.is_empty())
            .unwrap_or(true),
        "rejected entry must not persist: {raw}"
    );
}

#[tokio::test]
async fn r13_server_update_rejects_blanking_url_on_http() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    seed_mcp_config(
        &dir,
        serde_json::json!([{
            "name": "s1", "transport_type": "http", "url": "http://x/mcp",
        }]),
    );
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "s1", "url": "" });
    let err = match handler.handle_cmd("server.update", Some(data), &ctx).await {
        Ok(v) => panic!("blanking url on http must be rejected, got: {v:?}"),
        Err(e) => e,
    };
    assert!(err.contains("不可挂载"), "actual: {err}");

    // 事务 abort：盘上 url 保持原值
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(raw["servers"][0]["url"], "http://x/mcp", "actual: {raw}");
}

#[tokio::test]
async fn r13_server_update_tolerates_command_only_stdio() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    // 手写存量形态：command 直填、无 url（CLI 写盘同款）——不受结构闸连带。
    seed_mcp_config(
        &dir,
        serde_json::json!([{ "name": "legacy", "command": "python" }]),
    );
    let ctx = make_ctx(&dir);

    let out = handler
        .handle_cmd(
            "server.update",
            Some(serde_json::json!({ "name": "legacy", "description": "d" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["updated"], true);
}

// env：env 行语法闸——与 headers 同纪律（统一定义
// nemesis_config::validate_mcp_env_line），坏行写入面 loud 拒绝，不再
// 静默落盘等挂载期无声消失。

#[tokio::test]
async fn r13_server_add_rejects_illegal_env_line() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.mcp.json"),
        serde_json::to_string_pretty(&nemesis_config::McpConfig::default()).unwrap(),
    )
    .unwrap();
    let ctx = make_ctx(&dir);

    for bad in ["API_KEY", "MY KEY=v", "K=vault:", "K=vault: name"] {
        let data = serde_json::json!({
            "name": "e1", "command": "node", "env": ["GOOD=1", bad],
        });
        let err = match handler.handle_cmd("server.add", Some(data), &ctx).await {
            Ok(v) => panic!("bad env '{bad}' must be rejected, got: {v:?}"),
            Err(e) => e,
        };
        assert!(err.contains("env 校验失败"), "'{bad}' → wrong error: {err}");
    }

    // 合法 env 正常落盘
    let ok = serde_json::json!({
        "name": "e2", "command": "node", "env": ["GOOD=1", "T=vault:alias"],
    });
    handler
        .handle_cmd("server.add", Some(ok), &ctx)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn r13_server_update_env_new_line_rejected_masked_tolerated() {
    let handler = McpHandler::new();
    let dir = tempfile::tempdir().unwrap();
    seed_mcp_config(
        &dir,
        serde_json::json!([{
            "name": "s1", "command": "node", "env": ["TOKEN=real-value"],
        }]),
    );
    let ctx = make_ctx(&dir);

    // 新坏行 loud 拒绝，事务 abort 盘上原值
    let bad = serde_json::json!({
        "name": "s1", "env": ["TOKEN=****", "BROKEN"],
    });
    let err = match handler.handle_cmd("server.update", Some(bad), &ctx).await {
        Ok(v) => panic!("new bad env must be rejected, got: {v:?}"),
        Err(e) => e,
    };
    assert!(err.contains("env 校验失败"), "actual: {err}");
    let raw: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        raw["servers"][0]["env"],
        serde_json::json!(["TOKEN=real-value"]),
        "rejected update must not persist: {raw}"
    );

    // 掩码透传 + 新合法行成功
    let good = serde_json::json!({
        "name": "s1", "env": ["TOKEN=****", "EXTRA=1"],
    });
    handler
        .handle_cmd("server.update", Some(good), &ctx)
        .await
        .unwrap()
        .unwrap();
    let raw = std::fs::read_to_string(dir.path().join("config/config.mcp.json")).unwrap();
    assert!(raw.contains("TOKEN=real-value"), "掩码须还原原值: {raw}");
    assert!(raw.contains("EXTRA=1"), "新合法行须落盘: {raw}");
}

// ---------------------------------------------------------------------------
// BUG-20261228-083：Dashboard 接入即启用——`server.add` 与 CLI `mcp add` /
// Forge installer / manager CRUD 同源语义（文件开关 config.mcp.json
// `enabled` 翻 true + 主开关 config.json `mcp.enabled` 同步）。此前唯独
// Dashboard 不翻：server 落盘但开关仍关——徽标「未启用」、重启后工具
// 静默消失、页面无启用入口。失败路径（重名 / 主开关同步失败）零副作用。
// ---------------------------------------------------------------------------

fn mcp_disk_path(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("config/config.mcp.json")
}

/// 写一份带显式开关的 config.mcp.json（原文 = 紧凑形态，任何改写都破坏字节）。
fn seed_mcp_config_enabled(
    dir: &tempfile::TempDir,
    enabled: bool,
    servers: serde_json::Value,
) -> String {
    let cfg_dir = dir.path().join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let text = serde_json::json!({ "enabled": enabled, "servers": servers }).to_string();
    std::fs::write(cfg_dir.join("config.mcp.json"), &text).unwrap();
    text
}

/// 在 home 写一份主配置 config.json（原文落盘）。
fn seed_main_config_raw(dir: &tempfile::TempDir, text: &str) -> std::path::PathBuf {
    let path = dir.path().join("config.json");
    std::fs::write(&path, text).unwrap();
    path
}

fn read_json(path: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

async fn mcp_add(
    h: &McpHandler,
    ctx: &RequestContext,
    name: &str,
) -> Result<Option<serde_json::Value>, String> {
    let data = serde_json::json!({ "name": name, "command": "cmd-x" });
    h.handle_cmd("server.add", Some(data), ctx).await
}

fn disk_server_names(dir: &tempfile::TempDir) -> Vec<String> {
    let disk = read_json(&mcp_disk_path(dir));
    disk["servers"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|s| s["name"].as_str().unwrap_or("?").to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// 出厂形态（开关关 + 零 server）接入 → 文件开关翻 true，status 同源。
#[tokio::test]
async fn b083_server_add_flips_file_switch_enabled_true() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    seed_mcp_config_enabled(&dir, false, serde_json::json!([]));
    let h = McpHandler::new();

    let out = mcp_add(&h, &ctx, "alpha").await.unwrap().unwrap();
    assert_eq!(out["added"], true, "{out}");
    let disk = read_json(&mcp_disk_path(&dir));
    assert_eq!(disk["enabled"], true, "接入即启用：{disk}");
    assert_eq!(disk["servers"][0]["name"], "alpha");

    let st = h.handle_cmd("status", None, &ctx).await.unwrap().unwrap();
    assert_eq!(st["enabled"], true, "status: {st}");
    assert_eq!(st["servers_count"], 1, "status: {st}");
}

/// 开关关 + 已有存量 server → 接入后存量原样保留、开关翻 true。
#[tokio::test]
async fn b083_server_add_enables_and_keeps_existing_servers() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    seed_mcp_config_enabled(
        &dir,
        false,
        serde_json::json!([{ "name": "old", "command": "svc" }]),
    );
    let h = McpHandler::new();

    mcp_add(&h, &ctx, "new").await.unwrap().unwrap();
    assert_eq!(
        disk_server_names(&dir),
        vec!["old".to_string(), "new".to_string()]
    );
    assert_eq!(read_json(&mcp_disk_path(&dir))["enabled"], true);
}

/// 重名拒绝零副作用：config.mcp.json 与 config.json 逐字节不变。
#[tokio::test]
async fn b083_server_add_duplicate_is_zero_side_effect() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let mcp_text = seed_mcp_config_enabled(
        &dir,
        false,
        serde_json::json!([{ "name": "alpha", "command": "svc" }]),
    );
    let main_text = r#"{"mcp": {"enabled": false}}"#;
    let main = seed_main_config_raw(&dir, main_text);
    let h = McpHandler::new();

    let err = mcp_add(&h, &ctx, "alpha").await.unwrap_err();
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(
        std::fs::read_to_string(mcp_disk_path(&dir)).unwrap(),
        mcp_text,
        "重名不得改写 MCP 配置"
    );
    assert_eq!(
        std::fs::read_to_string(&main).unwrap(),
        main_text,
        "重名不得翻主开关"
    );
}

/// 主开关关闭（手编 config.json mcp.enabled=false）→ 接入同步翻 true、
/// 其余键原样保留；响应标 restart_required（运行中 gateway 无 MCP 装配，
/// 重启才挂载）。
#[tokio::test]
async fn b083_server_add_syncs_master_switch_when_off() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    seed_mcp_config_enabled(&dir, false, serde_json::json!([]));
    let main = seed_main_config_raw(
        &dir,
        r#"{"agents": {"max_turns": 7}, "mcp": {"enabled": false}}"#,
    );
    let h = McpHandler::new();

    let out = mcp_add(&h, &ctx, "alpha").await.unwrap().unwrap();
    assert_eq!(out["added"], true, "{out}");
    assert_eq!(out["restart_required"], true, "{out}");
    let cfg = read_json(&main);
    assert_eq!(cfg["mcp"]["enabled"], true, "主开关同步：{cfg}");
    assert_eq!(cfg["agents"]["max_turns"], 7, "其余键保留：{cfg}");
    let disk = read_json(&mcp_disk_path(&dir));
    assert_eq!(disk["enabled"], true);
    assert_eq!(disk["servers"][0]["name"], "alpha");
}

/// 主开关已开 → config.json 逐字节不重写、restart_required=false。
#[tokio::test]
async fn b083_server_add_master_already_on_not_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    seed_mcp_config_enabled(&dir, false, serde_json::json!([]));
    let main_text = r#"{ "mcp" : { "enabled" : true } , "agents": {} }"#;
    let main = seed_main_config_raw(&dir, main_text);
    let h = McpHandler::new();

    let out = mcp_add(&h, &ctx, "alpha").await.unwrap().unwrap();
    assert_eq!(out["added"], true, "{out}");
    assert_eq!(out["restart_required"], false, "{out}");
    assert_eq!(
        std::fs::read_to_string(&main).unwrap(),
        main_text,
        "同态不重写"
    );
    assert_eq!(read_json(&mcp_disk_path(&dir))["enabled"], true);
}

/// home 缺席 → 只翻文件开关，不碰任何主配置。
#[tokio::test]
async fn b083_server_add_without_home_skips_master_sync() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = RequestContext {
        home: None,
        ..make_ctx(&dir)
    };
    seed_mcp_config_enabled(&dir, false, serde_json::json!([]));
    let h = McpHandler::new();

    let out = mcp_add(&h, &ctx, "alpha").await.unwrap().unwrap();
    assert_eq!(out["added"], true, "{out}");
    assert_eq!(out["restart_required"], false, "{out}");
    assert!(
        !dir.path().join("config.json").exists(),
        "home 缺席不得创建主配置"
    );
    assert_eq!(read_json(&mcp_disk_path(&dir))["enabled"], true);
}

/// 主配置 config.json 缺席 → 不创建，接入照常。
#[tokio::test]
async fn b083_server_add_without_main_config_does_not_create_it() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    seed_mcp_config_enabled(&dir, false, serde_json::json!([]));
    let h = McpHandler::new();

    let out = mcp_add(&h, &ctx, "alpha").await.unwrap().unwrap();
    assert_eq!(out["added"], true, "{out}");
    assert_eq!(out["restart_required"], false, "{out}");
    assert!(
        !dir.path().join("config.json").exists(),
        "主配置缺席不得创建"
    );
    assert_eq!(read_json(&mcp_disk_path(&dir))["enabled"], true);
}

/// 主开关同步失败（mcp 段非对象 / 顶层非对象）→ loud Err 且 server 零写入
/// （先同步主开关后落盘——与 CLI `mcp add` 同序，杜绝「server 已落盘、
/// 总开关未翻」半成功态）。
#[tokio::test]
async fn b083_server_add_master_sync_failure_writes_nothing() {
    for (main_text, needle) in [
        (r#"{"mcp": false}"#, "mcp 段必须是对象"),
        (r#"{"mcp": "on"}"#, "mcp 段必须是对象"),
        (r#"[]"#, "顶层必须是对象"),
        ("3", "顶层必须是对象"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let ctx = make_ctx(&dir);
        let mcp_text = seed_mcp_config_enabled(&dir, false, serde_json::json!([]));
        let main = seed_main_config_raw(&dir, main_text);
        let h = McpHandler::new();

        let err = mcp_add(&h, &ctx, "alpha").await.unwrap_err();
        assert!(err.contains(needle), "main={main_text} actual: {err}");
        assert_eq!(
            std::fs::read_to_string(mcp_disk_path(&dir)).unwrap(),
            mcp_text,
            "同步失败不得落 server（main={main_text}）"
        );
        assert_eq!(
            std::fs::read_to_string(&main).unwrap(),
            main_text,
            "同步失败不得改写 config.json（main={main_text}）"
        );
    }
}
